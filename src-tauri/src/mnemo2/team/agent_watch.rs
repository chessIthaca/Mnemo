// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Following a worker that runs as a Claude Code agent.
//!
//! The lead launches such an agent with its own Agent tool, so Mnemo has no
//! session to watch. The agent is registered by the WorktreeCreate claim, by
//! the launch sweep that finds its transcript while a lead is attached, or by
//! the lead (`team_agent_started`), and Mnemo then reads the agent's transcript, the `agent-<id>.jsonl` file
//! Claude Code writes under `~/.claude/projects/<slug>/<session>/subagents/`,
//! for the three facts a worker's session would give it: when it last did
//! something, how many tool calls it made and how many tokens it used. The
//! agent's `SubagentHandback` call in the current run says it has ended, and
//! its message is the run's report. The `finished` flag of the
//! `agent-<id>.meta.json` beside it is also set while the agent only waits on
//! its own background work, so it ends a run without a hand-back only after
//! the stall window of silence — and only when no background command it
//! started is still pending: a task notification in the transcript ends one,
//! and one pending past [`BACKGROUND_CAP_MS`] no longer holds the fallback
//! back. A watcher task turns silence and the end into one notice each.
//!
//! The transcript is read incrementally: each worker keeps the byte offset
//! after its last complete line, so a long transcript is never parsed twice.
//! Malformed lines are skipped. Nothing outside `~/.claude/projects` and the
//! file the lead named is ever read.
//!
//! A worker placed on a paired host runs as a Claude Code session the lead
//! started there over SSH (plan 5e64ccd5). Its transcript lives on the host,
//! so each pass asks the host (`claude.watch`) instead and keeps the answer
//! ([`RemoteSeen`]); the same finish and stall rules then apply to it.

use mnemo::project::git_seam::{Git, Untracked};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{broadcast, Mutex};
use tokio::task::JoinHandle;

use mnemo::app::worktrees::is_link_or_junction;
use mnemo::config::PricingEntry;
use mnemo::provider::Role;

use crate::mnemo2::dispatch_routing::DispatchRoutingRow;
use crate::mnemo2::phase3;
use crate::mnemo2::pricing::{agent_cost, AgentCost, ModelTokens, TokenSums};
use crate::mnemo2::runtime::TEAM_NOTICE_PREFIX;

use super::agent_log;
use super::claude_node::{ClaudeWatch, ClaudeWatchAnswer, CLAUDE_WATCH};
use super::dispatch::BoxFuture;
use super::pump::save_workers;
use super::record::{
    agent_back_to_work, append_inbox, fresh_launch_token, unfinished_agent_error, HandedBack,
    InboxEntry, InboxKind, MessageSender, WorkerRecord, WorkerStatus,
};
use super::remote::RemoteWorkers;
use super::{BoardSignal, TeamRuntime};

/// How long a transcript may stay unchanged before the agent counts as
/// stalled. Fixed: there is no setting.
pub(super) const STALL_MS: u128 = 10 * 60 * 1000;

/// How long a background command an agent started may stay unreported before
/// it stops holding the silence fallback back: a lost task notification must
/// not keep a worker working forever. Fixed: there is no setting.
pub(super) const BACKGROUND_CAP_MS: u128 = 2 * 60 * 60 * 1000;

/// How often the watcher looks.
const WATCH_INTERVAL: Duration = Duration::from_secs(60);

/// How often the watcher looks for the launched agent of an agent worker
/// that waits for its launch while a lead is attached
/// ([`TeamRuntime::sweep_launched_agents`]).
const LAUNCH_SWEEP_INTERVAL: Duration = Duration::from_secs(10);

/// How long after its dispatch an agent worker's agent may stay unfound
/// before the lead gets one notice asking for `team_agent_started`.
pub(super) const UNFOUND_AGENT_MS: u128 = 3 * 60 * 1000;

/// What Mnemo knows about one registered agent, as `team_status` reports it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct AgentView {
    pub(super) id: String,
    pub(super) transcript: Option<String>,
    pub(super) last_activity_ms: Option<u128>,
    pub(super) tool_calls: u64,
    pub(super) tokens: u64,
    /// The transcript's token sums by kind, each assistant message once.
    pub(super) usage: TokenSums,
    /// When the current run's first transcript line was written.
    pub(super) started_ms: Option<u128>,
    /// What the transcript's tokens cost at the Claude prices.
    pub(super) cost: AgentCost,
    pub(super) finished: bool,
    pub(super) stalled: bool,
    /// The agent waits on a background command it started that has not
    /// reported back (within [`BACKGROUND_CAP_MS`]).
    pub(super) waiting_on_background: bool,
}

impl AgentView {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "transcript": self.transcript,
            "last_activity_ms": self.last_activity_ms,
            "tool_calls": self.tool_calls,
            "tokens": self.tokens,
            "input_tokens": self.usage.input_tokens,
            "output_tokens": self.usage.output_tokens,
            "cache_read_tokens": self.usage.cache_read_tokens,
            "cache_write_tokens": self.usage.cache_write_tokens,
            "started_ms": self.started_ms,
            "cost_micros": self.cost.micros,
            "cost_note": self.cost.note(),
            "finished": self.finished,
            "stalled": self.stalled,
            "waiting_on_background": self.waiting_on_background,
        })
    }
}

/// The reading state of one registered agent.
///
/// The counters and the turn state are read by the node's Claude session watch
/// too ([`super::claude_node`]), which follows a transcript without a
/// registration.
#[derive(Default)]
pub(super) struct Observed {
    /// The agent id this state belongs to; a new registration starts over.
    agent_id: String,
    /// The file the counters were read from.
    path: Option<PathBuf>,
    /// Bytes read from the file, including the unfinished `tail`.
    offset: u64,
    /// The unfinished last line, kept so nothing is read twice.
    tail: Vec<u8>,
    /// A line longer than the cap is being skipped up to its newline.
    skipping: bool,
    /// The longest line kept; 0 means [`TAIL_CAP`]. Tests set a small one.
    cap: usize,
    /// Length and hash of the file's first bytes when last read: a changed
    /// hash means the file was replaced.
    fingerprint: Option<(u64, u64)>,
    /// Tool calls the transcript's assistant records carried.
    pub(super) tool_calls: u64,
    /// Tokens the transcript's assistant messages reported, all four kinds
    /// together.
    pub(super) tokens: u64,
    /// The same tokens by kind.
    pub(super) usage: TokenSums,
    /// The same tokens by kind and by `message.model`, so a mixed-model
    /// transcript is priced per model.
    pub(super) usage_by_model: BTreeMap<String, ModelTokens>,
    /// The id of the last assistant message counted: Claude Code writes one
    /// line per content block, each repeating the message's id and usage,
    /// and those lines follow each other, so a repeat is skipped.
    last_message_id: Option<String>,
    /// The timestamp of the first line past the run floor: when the current
    /// run started.
    pub(super) started_ms: Option<u128>,
    /// Who spoke last in the transcript: the turn's last word.
    pub(super) last_role: Option<Role>,
    /// The latest non-null `stop_reason` among the current turn's assistant
    /// records.
    pub(super) last_stop: Option<String>,
    /// Whether the latest assistant record ended by asking for a tool.
    pub(super) last_tool_use: bool,
    /// When Mnemo first saw this registration: the silence clock when
    /// neither a transcript nor the record says anything.
    registered_ms: u128,
    /// A stall notice went out for the current silent spell.
    stall_noticed: bool,
    /// The worker turn whose run's finish was handed to the runtime: each
    /// run (agent and turn) is finished once, however short it was.
    handled_turns: Option<u32>,
    /// The transcript's length when the current run was started by a
    /// continuation or fix round: a finish counts only once the transcript
    /// grew past it, so the previous run's finished flag is not taken for
    /// this run's.
    run_floor: Option<u64>,
    /// When the current run was started by a continuation or fix round: the
    /// silence clock starts there, not at the old transcript's last write.
    run_start_ms: u128,
    /// The transcript offset before which the agent's usage belongs to an
    /// earlier record: a follow-up audit that continues the earlier audit's
    /// agent counts only what that agent spent after the continuation point
    /// (plan 194c2961). It is separate from `run_floor`, which a fix round and
    /// a resume of the same worker also set while their cost stays the agent's
    /// whole cost; only [`super::audit::ContinuedAgent`] sets this one, and
    /// [`Observed::reset_reading`] keeps it, since it is the record's.
    cost_floor: Option<u64>,
    /// The byte offset just past the last line that handed the agent's report
    /// back (a `SubagentHandback` call): the run it lies in has ended.
    handback_at: Option<u64>,
    /// Background commands the agent started and that have not reported back
    /// yet: each id with the byte offset just past the record that started it.
    /// Claude Code flags a waiting agent finished, so these hold the silence
    /// fallback back, for up to [`BACKGROUND_CAP_MS`].
    pending_background: Vec<(String, u64)>,
    /// The byte offset just past the last assistant record read: the agent's
    /// last word. Past the record's `claude_agent_closed_at` it means the lead
    /// continued the agent after Mnemo closed its run (plan e9cc916d).
    last_assistant_end: Option<u64>,
    /// The worker turn count a "writing again during review" notice went out
    /// for: one per (worker, turns).
    writing_noticed: Option<u32>,
    /// A read found the file replaced or shrunk since the last look; the
    /// next look takes it.
    replaced: bool,
    /// The close point (`claude_agent_closed_at`) of a closed run whose
    /// transcript was replaced or shrank after it closed: what the agent
    /// wrote no longer tells a resume, so that run is never auto-resumed.
    resume_blocked_at: Option<u64>,
}

/// An agent run Mnemo finished itself, as the completed record shows it:
/// `team_agent_done` on the same run then neither finishes it twice nor
/// notifies twice. In memory only: a restart forgets it.
#[derive(Clone, Debug, PartialEq)]
struct AutoFinished {
    agent_id: String,
    generation: u64,
    turns: u32,
}

/// A registered agent whose transcript says it finished while its worker
/// still works: the run the watcher asks the runtime to finish.
#[derive(Clone, Debug)]
pub(super) struct FinishedRun {
    pub(super) worker_id: String,
    pub(super) agent_id: String,
    /// The worker's turn count when the finish was seen: with the worker and
    /// the agent, the run's key.
    pub(super) turns: u32,
    /// The agent's transcript, for its last message; `None` for a remote
    /// worker, whose transcript lives on its host.
    pub(super) transcript: Option<String>,
    /// The run's report as already read: a remote worker's last assistant
    /// text from its host, or a local agent's hand-back message; preferred
    /// over reading `transcript`.
    pub(super) report: Option<String>,
}

/// What the latest `claude.watch` answer said about a remote agent worker's
/// Claude Code session on its host (plan 5e64ccd5): the facts [`look`] builds
/// the worker's [`AgentView`] from, without touching the hub's filesystem.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RemoteSeen {
    /// The session (transcript file stem) the host found, if any.
    pub(super) session: Option<String>,
    /// The transcript's path on the host.
    pub(super) transcript: Option<String>,
    /// The transcript's length in bytes.
    pub(super) size: u64,
    /// When the transcript last changed, in the host's Unix milliseconds.
    pub(super) last_activity_ms: Option<u64>,
    pub(super) tool_calls: u64,
    pub(super) tokens: u64,
    /// The session's tokens by kind and model.
    pub(super) usage_by_model: BTreeMap<String, ModelTokens>,
    /// When the session's transcript began, in the host's Unix milliseconds.
    pub(super) started_ms: Option<u64>,
    /// Whether the session's last word ended an assistant turn.
    pub(super) turn_ended: bool,
    /// The ended turn's last assistant text: the run's report.
    pub(super) last_text: Option<String>,
    /// The latest call failed (the facts above are from an earlier answer):
    /// the hub cannot tell whether a session exists, so it is no reason to
    /// hand the worker back.
    pub(super) failed: bool,
}

/// The report of an agent that ended without a final message.
pub(super) const NO_FINAL_MESSAGE: &str =
    "The Claude Code agent finished without a final message.";

#[derive(Default)]
struct Inner {
    states: HashMap<String, Observed>,
    /// The agent runs Mnemo finished itself, by worker id.
    auto_finished: HashMap<String, AutoFinished>,
    /// What each remote agent worker's host last said about its session, by
    /// worker id.
    remote_seen: HashMap<String, RemoteSeen>,
    /// A pass recorded a remote session on a worker record: the runtime saves
    /// the records after the pass.
    discovered: bool,
    /// Tests only: run a watcher pass right after a continuation or fix
    /// round put its worker back to work, and keep the runs it found.
    #[cfg(test)]
    probe: Option<Vec<FinishedRun>>,
    /// The agent workers whose unfound agent the lead was told about, with
    /// the launch window (`agent_since_ms`) the notice was for: one notice
    /// per worker and window.
    unfound_noticed: HashMap<String, u128>,
    /// Where the transcripts live; `~/.claude/projects` unless a test says
    /// otherwise.
    projects_root: Option<PathBuf>,
    /// The watcher task, while one runs.
    task: Option<JoinHandle<()>>,
}

/// Every registered agent's reading state, shared with the watcher task.
#[derive(Clone, Default)]
pub(super) struct AgentWatch {
    inner: Arc<StdMutex<Inner>>,
    /// The user's `[[pricing]]` rows, shared with the runtime: they beat the
    /// built-in Claude prices.
    pricing: Arc<std::sync::RwLock<Vec<PricingEntry>>>,
}

impl AgentWatch {
    /// A watch that prices agents with the runtime's pricing rows.
    pub(super) fn with_pricing(pricing: Arc<std::sync::RwLock<Vec<PricingEntry>>>) -> Self {
        Self {
            inner: Arc::default(),
            pricing,
        }
    }

    /// The cost of per-model token sums at the current prices.
    fn cost_of(&self, usage_by_model: &BTreeMap<String, ModelTokens>) -> AgentCost {
        let pricing = self.pricing.read().unwrap_or_else(|e| e.into_inner());
        agent_cost(usage_by_model, &pricing)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Point the locator at another projects folder. Tests only.
    #[cfg(test)]
    pub(super) fn set_projects_root_for_test(&self, root: PathBuf) {
        self.lock().projects_root = Some(root);
    }

    /// Note that the lead was told `worker_id`'s agent was not found in the
    /// launch window starting at `since_ms`. Returns `false` when it was
    /// told already, so the notice goes out once.
    pub(super) fn note_unfound(&self, worker_id: &str, since_ms: u128) -> bool {
        self.lock()
            .unfound_noticed
            .insert(worker_id.to_string(), since_ms)
            != Some(since_ms)
    }

    /// Forget a worker's reading state (a new registration, or the worker
    /// is gone), the host's last answer about it included.
    pub(super) fn forget(&self, worker_id: &str) {
        let mut inner = self.lock();
        inner.states.remove(worker_id);
        inner.remote_seen.remove(worker_id);
    }

    /// What the host last said about a remote agent worker's session.
    pub(super) fn remote_seen(&self, worker_id: &str) -> Option<RemoteSeen> {
        self.lock().remote_seen.get(worker_id).cloned()
    }

    /// Whether a pass recorded a remote session since the last call.
    fn take_discovered(&self) -> bool {
        std::mem::take(&mut self.lock().discovered)
    }

    /// Remember that Mnemo finished `worker`'s agent run itself; `worker` is
    /// the completed record.
    pub(super) fn mark_auto_finished(&self, worker: &WorkerRecord) {
        let Some(agent_id) = worker.claude_agent_id.clone() else {
            return;
        };
        self.lock().auto_finished.insert(
            worker.id.clone(),
            AutoFinished {
                agent_id,
                generation: worker.generation,
                turns: worker.turns,
            },
        );
    }

    /// Whether `worker` is still exactly the completed record of a run Mnemo
    /// finished itself.
    pub(super) fn auto_finished(&self, worker: &WorkerRecord) -> bool {
        worker.status == WorkerStatus::Completed
            && self.lock().auto_finished.get(&worker.id).is_some_and(|run| {
                Some(run.agent_id.as_str()) == worker.claude_agent_id.as_deref()
                    && run.generation == worker.generation
                    && run.turns == worker.turns
            })
    }

    /// Forget a run Mnemo finished itself (the lead marked it failed).
    pub(super) fn clear_auto_finished(&self, worker_id: &str) {
        self.lock().auto_finished.remove(worker_id);
    }

    /// Where an agent run that closes now ends in its transcript (plan
    /// e9cc916d): the larger of what the watch has read of the agent's
    /// transcript and the file's length, so nothing the agent wrote before the
    /// close is later taken for a resumed run. `None` without a registered
    /// agent or anything known about its transcript.
    pub(super) fn close_point(&self, worker: &WorkerRecord) -> Option<u64> {
        let agent_id = worker.claude_agent_id.as_deref()?;
        let read = self
            .lock()
            .states
            .get(&worker.id)
            .filter(|observed| observed.agent_id == agent_id && observed.path.is_some())
            .map(|observed| observed.offset);
        let file = if worker.remote.is_some() {
            None
        } else {
            worker
                .claude_agent_transcript
                .as_deref()
                .and_then(|path| std::fs::metadata(path).ok())
                .map(|meta| meta.len())
        };
        match (read, file) {
            (Some(read), Some(file)) => Some(read.max(file)),
            (read, file) => read.or(file),
        }
    }

    /// Whether the agent of a worker whose run Mnemo closed wrote an assistant
    /// record past the close point, as the last look read it.
    fn wrote_after_close(&self, worker: &WorkerRecord) -> bool {
        let (Some(agent_id), Some(closed_at)) =
            (worker.claude_agent_id.as_deref(), worker.claude_agent_closed_at)
        else {
            return false;
        };
        self.lock().states.get(&worker.id).is_some_and(|observed| {
            observed.agent_id == agent_id
                && observed.resume_blocked_at != Some(closed_at)
                && observed.last_assistant_end.is_some_and(|end| end > closed_at)
        })
    }

    /// Whether the auto-resume of `worker`'s closed run is blocked because
    /// its transcript was replaced or shrank after the close: its close point
    /// then says nothing about the file, so a new run floors at the file's
    /// length instead.
    pub(super) fn resume_blocked(&self, worker: &WorkerRecord) -> bool {
        worker.claude_agent_closed_at.is_some()
            && self.lock().states.get(&worker.id).is_some_and(|observed| {
                Some(observed.agent_id.as_str()) == worker.claude_agent_id.as_deref()
                    && observed.resume_blocked_at == worker.claude_agent_closed_at
            })
    }

    /// The run floor for a new run of `worker`'s registered agent: its close
    /// point (`claude_agent_closed_at`) while that still describes the file,
    /// else the transcript's length now ([`Self::note_run_start`]).
    pub(super) fn note_next_run_start(&self, worker: &WorkerRecord, now: u128) -> Option<u64> {
        match worker.claude_agent_closed_at {
            Some(at) if !self.resume_blocked(worker) => self.note_run_start_at(worker, now, at),
            _ => self.note_run_start(worker, now),
        }
    }

    /// Whether a "writing again" notice is due for `worker` now: once per
    /// (worker, turns). Marks it sent.
    fn take_writing_notice(&self, worker: &WorkerRecord) -> bool {
        let mut inner = self.lock();
        let Some(observed) = inner.states.get_mut(&worker.id) else {
            return false;
        };
        if observed.writing_noticed == Some(worker.turns) {
            return false;
        }
        observed.writing_noticed = Some(worker.turns);
        true
    }


    /// Look at a finish again on the next pass: finishing it failed, or no
    /// runtime could take it.
    fn retry_finish(&self, run: &FinishedRun) {
        if let Some(observed) = self.lock().states.get_mut(&run.worker_id) {
            if observed.agent_id == run.agent_id && observed.handled_turns == Some(run.turns) {
                observed.handled_turns = None;
            }
        }
    }

    /// A registered agent worker went back to work (a continuation or a fix
    /// round): its next finish must come from the transcript growing past
    /// where it is now, and its silence counts from now. Returns the floor
    /// for the caller to keep on the record, so a restart does not reopen the
    /// previous run; `None` when the worker has no registered agent.
    pub(super) fn note_run_start(&self, worker: &WorkerRecord, now: u128) -> Option<u64> {
        worker.claude_agent_id.as_ref()?;
        // A remote worker's transcript lives on its host: the floor is the
        // length the host last reported, never a hub path's.
        let local_len = || {
            worker
                .claude_agent_transcript
                .as_deref()
                .and_then(|path| std::fs::metadata(path).ok())
                .map_or(0, |meta| meta.len())
        };
        let len = if worker.remote.is_some() {
            self.lock().remote_seen.get(&worker.id).map_or(0, |seen| seen.size)
        } else {
            local_len()
        };
        self.note_run_start_at(worker, now, len)
    }

    /// [`Self::note_run_start`] with the floor given: a resumed run of the same
    /// agent starts where Mnemo closed the previous one
    /// (`claude_agent_closed_at`), so what the agent wrote since counts for it.
    /// The reading state is kept when it is the same agent's.
    pub(super) fn note_run_start_at(
        &self,
        worker: &WorkerRecord,
        now: u128,
        len: u64,
    ) -> Option<u64> {
        let agent_id = worker.claude_agent_id.clone()?;
        let mut inner = self.lock();
        let observed = inner.states.entry(worker.id.clone()).or_default();
        if observed.agent_id != agent_id {
            // The floors are set below, from this run's start.
            *observed = Observed::starting(&agent_id, now, None, worker.claude_agent_cost_floor);
        }
        observed.run_floor = Some(len);
        observed.run_start_ms = now;
        // A new run: a block on the previous run's resume no longer applies.
        observed.resume_blocked_at = None;
        observed.stall_noticed = false;
        // The new run starts with the first line past the new floor.
        observed.started_ms = None;
        Some(len)
    }

    /// Stop the watcher task, and wait until the aborted task is dropped (it
    /// lets go of what it holds only when the runtime polls it again).
    pub(super) async fn stop(&self) {
        let task = self.lock().task.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// Move a worker's run start `by_ms` into the past, as if the run had
    /// started that long ago. Tests only.
    #[cfg(test)]
    pub(super) fn backdate_run_start_for_test(&self, worker_id: &str, by_ms: u128) {
        if let Some(observed) = self.lock().states.get_mut(worker_id) {
            observed.run_start_ms = observed.run_start_ms.saturating_sub(by_ms);
        }
    }

    /// Lower a worker's line cap. Tests only.
    #[cfg(test)]
    pub(super) fn set_line_cap_for_test(&self, worker_id: &str, cap: usize) {
        if let Some(observed) = self.lock().states.get_mut(worker_id) {
            observed.cap = cap;
        }
    }

    /// The bytes of an unfinished line kept for a worker. Tests only.
    #[cfg(test)]
    pub(super) fn tail_len_for_test(&self, worker_id: &str) -> Option<usize> {
        self.lock().states.get(worker_id).map(|o| o.tail.len())
    }

    /// Whether a watcher task is running. Tests only.
    #[cfg(test)]
    pub(super) fn running_for_test(&self) -> bool {
        self.lock().task.is_some()
    }

    fn projects_root(&self) -> Option<PathBuf> {
        if let Some(root) = self.lock().projects_root.clone() {
            return Some(root);
        }
        #[cfg(test)]
        if let Some(root) = TEST_PROJECTS_ROOT.with(|root| root.borrow().clone()) {
            return Some(root);
        }
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|home| !home.is_empty())?;
        Some(PathBuf::from(home).join(".claude").join("projects"))
    }
}

#[cfg(test)]
thread_local! {
    /// The projects folder every watch on this test thread uses unless it
    /// was given its own: lets a test reach `TeamRuntime::open`'s watch.
    pub(super) static TEST_PROJECTS_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Whether `id` can be part of a transcript file name: Claude Code's agent
/// ids are short alphanumeric strings.
pub(super) fn valid_agent_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The newest `<root>/<slug>/<session>/subagents/agent-<agent_id>.jsonl`.
fn locate(root: &Path, agent_id: &str) -> Option<PathBuf> {
    if !valid_agent_id(agent_id) {
        return None;
    }
    let file = format!("agent-{agent_id}.jsonl");
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for slug in std::fs::read_dir(root).ok()?.flatten() {
        let Ok(sessions) = std::fs::read_dir(slug.path()) else {
            continue;
        };
        for session in sessions.flatten() {
            let candidate = session.path().join("subagents").join(&file);
            let Some(candidate) = confined(root, &candidate, agent_id) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&candidate) else {
                continue;
            };
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            if newest.as_ref().is_none_or(|(best, _)| modified > *best) {
                newest = Some((modified, candidate));
            }
        }
    }
    newest.map(|(_, path)| path)
}

/// The path when it is an existing file named exactly
/// `agent-<agent_id>.jsonl` whose canonical form lies under `root` and
/// whose own components below the root are not symlinks or junctions.
fn confined(root: &Path, path: &Path, agent_id: &str) -> Option<PathBuf> {
    if !valid_agent_id(agent_id) {
        return None;
    }
    let expected = format!("agent-{agent_id}.jsonl");
    if path.file_name()?.to_str()? != expected {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    let canonical_root = std::fs::canonicalize(root).ok()?;
    if !canonical.starts_with(&canonical_root)
        || canonical.file_name()?.to_str()? != expected
        || !std::fs::metadata(&canonical).ok()?.is_file()
    {
        return None;
    }
    // Walk the given spelling upward from the file to the projects root:
    // the file and every folder strictly below the root must not be a link,
    // and the walk must reach the root.
    let mut current = path;
    loop {
        if current == root {
            return Some(canonical);
        }
        let meta = std::fs::symlink_metadata(current).ok()?;
        if is_link_or_junction(&meta) {
            return None;
        }
        if std::fs::canonicalize(current).ok()? == canonical_root {
            // Another spelling of the root itself.
            return Some(canonical);
        }
        current = current.parent()?;
    }
}

/// What a transcript search found.
pub(super) struct Found {
    pub(super) path: Option<String>,
    /// The lead named a path that was not accepted.
    pub(super) ignored_given: bool,
}

/// Find an agent's transcript: the file the lead named when it is confined
/// to `~/.claude/projects` and named for the agent, else the documented
/// location.
pub(super) fn find_transcript(
    watch: &AgentWatch,
    agent_id: &str,
    given: Option<&str>,
) -> Found {
    let given = given
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let root = watch.projects_root();
    let mut ignored_given = false;
    if let Some(path) = given {
        match root.as_deref().and_then(|root| confined(root, &path, agent_id)) {
            Some(path) => {
                return Found {
                    path: Some(path.to_string_lossy().into_owned()),
                    ignored_given: false,
                }
            }
            None => ignored_given = true,
        }
    }
    let path = root
        .and_then(|root| locate(&root, agent_id))
        .map(|path| path.to_string_lossy().into_owned());
    Found {
        path,
        ignored_given,
    }
}

fn epoch_ms(time: std::time::SystemTime) -> u128 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Count one transcript line, which ends at byte offset `end`, into
/// `observed`; anything malformed adds nothing.
fn read_line(observed: &mut Observed, line: &[u8], end: u64) {
    // A CRLF line ends in `\r`, which JSON treats as whitespace like `\n`.
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    if observed.started_ms.is_none() && observed.run_floor.is_none_or(|floor| end > floor) {
        observed.started_ms = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(timestamp_ms);
    }
    if agent_log::handback_message(&value).is_some() {
        observed.handback_at = Some(end);
    }
    // A background command the agent started of its own: its task
    // notification, when it comes, is what lets the silence fallback apply.
    if let Some(id) = agent_log::background_start_id(&value) {
        observed.pending_background.push((id, end));
    }
    for id in agent_log::background_ended_ids(&value) {
        observed.pending_background.retain(|(pending, _)| *pending != id);
    }
    let Some(message) = value.get("message") else {
        return;
    };
    let assistant = message.get("role").and_then(Value::as_str) == Some("assistant")
        || value.get("type").and_then(Value::as_str) == Some("assistant");
    let user = message.get("role").and_then(Value::as_str) == Some("user")
        || value.get("type").and_then(Value::as_str) == Some("user");
    if user && !assistant {
        // A real user turn — not Claude Code's own bookkeeping and not a record
        // that only carries tool results — is the turn's last word: whatever
        // ended the previous turn no longer speaks for this one.
        let text = user_message_text(message);
        let only_results = message
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|blocks| {
                !blocks.is_empty()
                    && blocks.iter().all(|block| {
                        block.get("type").and_then(Value::as_str) == Some("tool_result")
                    })
            });
        if !only_results && !meta_user_entry(&value, &text) {
            observed.last_role = Some(Role::User);
            observed.last_stop = None;
        }
        return;
    }
    if !assistant {
        return;
    }
    observed.last_role = Some(Role::Assistant);
    observed.last_assistant_end = Some(end);
    observed.last_tool_use = message
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        });
    if let Some(stop) = message.get("stop_reason").and_then(Value::as_str) {
        observed.last_stop = Some(stop.to_string());
    }
    // A continued audit counts only what its agent wrote past its cost floor:
    // what lies before it is the earlier record's cost. The run floor cannot
    // gate this, since a fix round and a resume of the same worker set it while
    // their cost stays the agent's whole one.
    let counts_usage = observed.cost_floor.is_none_or(|floor| end > floor);
    if let Some(blocks) = message.get("content").and_then(Value::as_array) {
        let calls = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
            .count();
        if counts_usage {
            observed.tool_calls = observed.tool_calls.saturating_add(calls as u64);
        }
    }
    if let Some(usage) = message.get("usage") {
        // One line per content block, each repeating the message's id and
        // usage: the message counts once. The id is remembered below the floor
        // too, so a message split across it is counted at most once.
        if let Some(id) = message.get("id").and_then(Value::as_str) {
            if observed.last_message_id.as_deref() == Some(id) {
                return;
            }
            observed.last_message_id = Some(id.to_string());
        }
        if !counts_usage {
            return;
        }
        let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        let cache_write_tokens = count("cache_creation_input_tokens");
        // The 1-hour part of the cache writes, when the usage splits them;
        // without a split every write counts as a 5-minute one.
        let cache_write_1h_tokens = usage
            .get("cache_creation")
            .and_then(|split| split.get("ephemeral_1h_input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(cache_write_tokens);
        let sums = TokenSums {
            input_tokens: count("input_tokens"),
            output_tokens: count("output_tokens"),
            cache_read_tokens: count("cache_read_input_tokens"),
            cache_write_tokens,
            cache_write_1h_tokens,
        };
        observed.tokens = observed.tokens.saturating_add(sums.total());
        observed.usage.add(&sums);
        // A message that used nothing (Claude Code's own synthetic records)
        // names no model worth pricing.
        if sums.total() > 0 {
            let model = message.get("model").and_then(Value::as_str).unwrap_or("unknown");
            observed
                .usage_by_model
                .entry(model.to_string())
                .or_default()
                .add_request(&sums);
        }
    }
}

/// An RFC 3339 transcript timestamp in Unix milliseconds.
fn timestamp_ms(text: &str) -> Option<u128> {
    let parsed = chrono::DateTime::parse_from_rfc3339(text).ok()?;
    u128::try_from(parsed.timestamp_millis()).ok()
}

/// The longest unfinished line kept between looks; a longer line is skipped.
const TAIL_CAP: usize = 4 * 1024 * 1024;

/// How many leading bytes fingerprint a transcript file.
const FINGERPRINT_BYTES: u64 = 512;

/// How many bytes one read takes.
const CHUNK_BYTES: usize = 64 * 1024;

/// A hash of the file's first `len` bytes, `None` when they cannot be read.
fn fingerprint(file: &mut std::fs::File, len: u64) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != len {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    Some(hasher.finish())
}

impl Observed {
    /// A fresh reading state for `agent_id` at `at_ms`, seeded with the run
    /// floor and the cost floor the record carries: after a restart, or when
    /// the watch first sees the worker, the previous run's hand-back stays
    /// before the run floor, and a continued audit's earlier usage stays before
    /// the cost floor.
    fn starting(
        agent_id: &str,
        at_ms: u128,
        run_floor: Option<u64>,
        cost_floor: Option<u64>,
    ) -> Observed {
        Observed {
            agent_id: agent_id.to_string(),
            registered_ms: at_ms,
            run_floor,
            cost_floor,
            ..Observed::default()
        }
    }

    /// Forget everything read: the file is new or was replaced. The cost floor
    /// stays: it belongs to the record, not to the reading.
    fn reset_reading(&mut self) {
        self.offset = 0;
        self.tool_calls = 0;
        self.tokens = 0;
        self.usage = TokenSums::default();
        self.usage_by_model.clear();
        self.last_message_id = None;
        self.started_ms = None;
        self.last_role = None;
        self.last_stop = None;
        self.last_tool_use = false;
        self.tail.clear();
        self.skipping = false;
        self.fingerprint = None;
        self.handback_at = None;
        self.pending_background.clear();
        self.last_assistant_end = None;
    }

    /// Whether a background command the current run started has not reported
    /// back yet: the agent is waiting on its own work, not finished.
    fn waiting_on_background(&self) -> bool {
        self.pending_background
            .iter()
            .any(|(_, at)| self.run_floor.is_none_or(|floor| *at > floor))
    }

    /// Whether the agent wrote in the current run: an assistant record ends
    /// past the run floor. Claude Code's own lines after a turn end (tool
    /// results, meta entries) are no sign of a new run. Without a floor the
    /// whole transcript is the run.
    fn grown(&self) -> bool {
        self.run_floor.is_none_or(|floor| {
            self.last_assistant_end.is_some_and(|end| end > floor)
        })
    }

    /// Whether the agent handed its report back in the current run: after
    /// the transcript length the run started at, if a continuation started it.
    fn handed_back(&self) -> bool {
        self.handback_at
            .is_some_and(|at| self.run_floor.is_none_or(|floor| at > floor))
    }

    /// The longest line that is parsed.
    fn line_cap(&self) -> usize {
        if self.cap == 0 {
            TAIL_CAP
        } else {
            self.cap
        }
    }

    /// Count the complete lines in `tail`, keeping the unfinished rest.
    fn drain_lines(&mut self) {
        let cap = self.line_cap();
        // The file offset of the tail's first byte.
        let base = self.offset.saturating_sub(self.tail.len() as u64);
        let mut start = 0;
        while let Some(found) = self.tail[start..].iter().position(|byte| *byte == 10) {
            let end = start + found;
            if self.skipping {
                self.skipping = false;
            } else if end - start > cap {
                // A line over the cap is skipped, though it is complete.
            } else if end > start {
                let line = self.tail[start..end].to_vec();
                read_line(self, &line, base + end as u64 + 1);
            }
            start = end + 1;
        }
        self.tail.drain(..start);
        if self.skipping {
            self.tail.clear();
        } else if self.tail.len() > cap {
            // An unfinished line longer than the cap: skip it up to its newline.
            self.tail.clear();
            self.skipping = true;
        }
    }
}

/// Read what the file gained since the last look: only new bytes, in
/// chunks, and only complete lines are parsed.
pub(super) fn read_new(observed: &mut Observed, path: &Path, length: u64) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    // Shrunk, or its first bytes changed: a different file now.
    let replaced = length < observed.offset
        || observed
            .fingerprint
            .is_some_and(|(len, hash)| fingerprint(&mut file, len) != Some(hash));
    if replaced {
        observed.reset_reading();
        observed.replaced = true;
    }
    if length > observed.offset {
        if file.seek(SeekFrom::Start(observed.offset)).is_err() {
            return;
        }
        let mut remaining = length - observed.offset;
        let mut chunk = vec![0u8; CHUNK_BYTES];
        while remaining > 0 {
            let want = remaining.min(CHUNK_BYTES as u64) as usize;
            let Ok(got) = file.read(&mut chunk[..want]) else {
                break;
            };
            if got == 0 {
                break;
            }
            observed.tail.extend_from_slice(&chunk[..got]);
            observed.offset += got as u64;
            remaining -= got as u64;
            observed.drain_lines();
        }
    }
    let len = observed.offset.min(FINGERPRINT_BYTES);
    observed.fingerprint = fingerprint(&mut file, len).map(|hash| (len, hash));
}

/// Whether the agent's meta file says it ended.
fn meta_finished(transcript: &Path) -> bool {
    let meta = transcript.with_extension("meta.json");
    std::fs::read_to_string(meta)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("finished").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// What one look at a registered agent found.
pub(super) struct Looked {
    pub(super) view: AgentView,
    /// A transcript path found now that the record does not carry yet.
    pub(super) found: Option<String>,
}

/// Read a registered agent's transcript and report it. `None` when the
/// worker has no registered agent.
pub(super) fn look(watch: &AgentWatch, worker: &WorkerRecord, now: u128) -> Option<Looked> {
    let agent_id = worker.claude_agent_id.clone()?;
    if worker.remote.is_some() {
        return Some(look_remote(watch, worker, agent_id, now));
    }
    // The recorded file, or a fresh search when it is missing or gone.
    let root = watch.projects_root();
    let recorded = worker
        .claude_agent_transcript
        .as_deref()
        .map(PathBuf::from)
        .and_then(|path| confined(root.as_deref()?, &path, &agent_id));
    let mut found = None;
    let path = match recorded {
        Some(path) => Some(path),
        None => {
            let path = find_transcript(watch, &agent_id, None).path.map(PathBuf::from);
            if let Some(path) = &path {
                found = Some(path.to_string_lossy().into_owned());
            }
            path
        }
    };
    let mut inner = watch.lock();
    let observed = inner.states.entry(worker.id.clone()).or_default();
    if observed.agent_id != agent_id {
        *observed = Observed::starting(
            &agent_id,
            now,
            worker.claude_agent_run_floor,
            worker.claude_agent_cost_floor,
        );
    }
    if observed.path != path {
        observed.path = path.clone();
        observed.reset_reading();
    }
    let mut last_activity = None;
    let mut meta_done = false;
    if let Some(path) = &path {
        if let Ok(meta) = std::fs::metadata(path) {
            last_activity = meta.modified().ok().map(epoch_ms);
            read_new(observed, path, meta.len());
        }
        meta_done = meta_finished(path);
    }
    // A transcript replaced or shrunk after its run closed says nothing
    // about a resume of that run any more.
    if std::mem::take(&mut observed.replaced) {
        if let Some(at) = worker.claude_agent_closed_at {
            observed.resume_blocked_at = Some(at);
        }
    }
    // With a transcript, its last write (or the current run's start, when
    // later); without one, the record's last activity, which survives a
    // restart, so an agent whose transcript is gone can still stall.
    let last = match last_activity {
        Some(written) => written.max(observed.run_start_ms),
        None if worker.last_activity_ms > 0 => worker.last_activity_ms.max(observed.run_start_ms),
        None => observed.registered_ms.max(observed.run_start_ms),
    };
    let running = matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing);
    let silent = now.saturating_sub(last) >= STALL_MS;
    // The agent's hand-back in the current run ends it. Claude Code also
    // flags an agent finished while it only waits on its own background
    // work, so the flag alone ends a run only once the transcript grew in
    // this run and then stayed silent for the stall window.
    let grown = observed.grown();
    // An agent that waits on a background command it started writes nothing
    // while it waits, and Claude Code flags it finished all the same: those
    // commands hold the silence fallback and the stall notice back, up to
    // [`BACKGROUND_CAP_MS`], which a lost notification cannot outlast.
    let waiting =
        observed.waiting_on_background() && now.saturating_sub(last) < BACKGROUND_CAP_MS;
    let finished = observed.handed_back() || (meta_done && grown && silent && !waiting);
    let stalled = running && !finished && silent && !waiting;
    let (usage, started_ms, usage_by_model) =
        (observed.usage, observed.started_ms, observed.usage_by_model.clone());
    let (tool_calls, tokens) = (observed.tool_calls, observed.tokens);
    drop(inner);
    Some(Looked {
        view: AgentView {
            id: agent_id,
            transcript: path.map(|path| path.to_string_lossy().into_owned()),
            last_activity_ms: last_activity,
            tool_calls,
            tokens,
            usage,
            started_ms,
            cost: watch.cost_of(&usage_by_model),
            finished,
            stalled,
            waiting_on_background: waiting,
        },
        found,
    })
}

/// [`look`] for a remote agent worker: its view comes from the host's last
/// `claude.watch` answer ([`RemoteSeen`]), never from the hub's filesystem. The
/// finish and stall rules are the local ones, except that a worker whose host
/// is away never counts as stalled (it is offline, not silent).
fn look_remote(watch: &AgentWatch, worker: &WorkerRecord, agent_id: String, now: u128) -> Looked {
    let mut inner = watch.lock();
    let seen = inner.remote_seen.get(&worker.id).cloned().unwrap_or_default();
    let observed = inner.states.entry(worker.id.clone()).or_default();
    if observed.agent_id != agent_id {
        *observed = Observed::starting(
            &agent_id,
            now,
            worker.claude_agent_run_floor,
            worker.claude_agent_cost_floor,
        );
    }
    // Whatever the host reports is what this record's agent spent: a remote
    // audit is never continued (`continuable_audit_agent` needs a local
    // transcript), so there is no cost floor to apply here.
    observed.offset = seen.size;
    observed.tool_calls = seen.tool_calls;
    observed.tokens = seen.tokens;
    let last_activity = seen.last_activity_ms.map(u128::from);
    let finished = seen.turn_ended;
    let last = match last_activity {
        Some(written) => written.max(observed.run_start_ms),
        None if worker.last_activity_ms > 0 => worker.last_activity_ms.max(observed.run_start_ms),
        None => observed.registered_ms.max(observed.run_start_ms),
    };
    let running = matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing);
    let offline = worker
        .remote
        .as_ref()
        .is_some_and(|remote| remote.offline_since_ms.is_some());
    let stalled = running && !finished && !offline && now.saturating_sub(last) >= STALL_MS;
    // The host follows the whole session; a continuation's run starts when
    // the hub put the worker back to work.
    let started_ms = if observed.run_start_ms > 0 {
        Some(observed.run_start_ms)
    } else {
        seen.started_ms.map(u128::from)
    };
    drop(inner);
    let mut usage = TokenSums::default();
    for tokens in seen.usage_by_model.values() {
        usage.add(&tokens.all);
    }
    Looked {
        view: AgentView {
            id: agent_id,
            transcript: seen
                .transcript
                .clone()
                .or_else(|| worker.claude_agent_transcript.clone()),
            last_activity_ms: last_activity,
            tool_calls: seen.tool_calls,
            tokens: seen.tokens,
            usage,
            started_ms,
            // A host too old to report its models says only a total: unknown,
            // never zero.
            cost: if seen.usage_by_model.is_empty() && seen.tokens > 0 {
                AgentCost {
                    micros: None,
                    unpriced: vec!["the host's model".to_string()],
                }
            } else {
                watch.cost_of(&seen.usage_by_model)
            },
            finished,
            stalled,
            waiting_on_background: false,
        },
        found: None,
    }
}

/// When an agent worker's agent can have started: its dispatch, or the last
/// reroute onto the agent tier when it moved there later. A transcript written
/// before it is not this worker's.
pub(super) fn agent_since_ms(worker: &WorkerRecord) -> u128 {
    worker
        .reroutes
        .iter()
        .filter_map(|row| match row {
            DispatchRoutingRow::LeadReroute { ts, .. }
            | DispatchRoutingRow::UserReroute { ts, .. } => Some(u128::from(*ts)),
            _ => None,
        })
        .fold(worker.created_at_ms, u128::max)
}

impl TeamRuntime {
    /// One look at a worker's registered agent, remembering a transcript
    /// path found late and the agent's last activity on the record.
    pub(super) async fn agent_view(&self, worker: &WorkerRecord) -> Option<AgentView> {
        refresh(&self.records, &self.agent_watch, worker).await
    }

    /// Start the watcher when an agent worker is Working or Fixing (its
    /// agent registered or still awaited) and no watcher runs. Each pass
    /// also runs the hand-back check while no lead is attached.
    ///
    /// Boxed: the hand-back check may register a launched agent, which
    /// starts the watch again, so this future's type must not be inferred
    /// through the watch task's own.
    pub(super) fn ensure_agent_watch(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let wanted = self
                .records
                .lock()
                .await
                .iter()
                .any(keeps_watch);
            if !wanted {
                return;
            }
            let mut inner = self.agent_watch.lock();
            if inner.task.as_ref().is_some_and(|task| !task.is_finished()) {
                return;
            }
            let records = self.records.clone();
            let signals = self.signals.clone();
            let watch = self.agent_watch.clone();
            let remote = self.remote.clone();
            // The runtime, to finish a worker whose agent ended; set once the
            // runtime holds its own Arc (`attach_board`).
            let limits = self.usage_limits.clone();
            inner.task = Some(tokio::spawn(async move {
                let mut since_pass = Duration::ZERO;
                loop {
                    // The launch sweep runs every few seconds; the full pass
                    // once a minute.
                    tokio::time::sleep(LAUNCH_SWEEP_INTERVAL).await;
                    if let Some(team) = limits.team() {
                        team.sweep_launched_agents().await;
                    }
                    since_pass += LAUNCH_SWEEP_INTERVAL;
                    if since_pass < WATCH_INTERVAL {
                        continue;
                    }
                    since_pass = Duration::ZERO;
                    let (keep, finished, _stalled, resumed) =
                        tick(&records, &signals, &watch, &remote).await;
                    match limits.team() {
                        Some(team) => team.after_agent_watch(&finished, &resumed).await,
                        None => {
                            for run in &finished {
                                watch.retry_finish(run);
                            }
                        }
                    }
                    if !keep {
                        return;
                    }
                }
            }));
        })
    }

    /// Arm the run-start probe ([`TeamRuntime::probe_run_start`]). Tests only.
    #[cfg(test)]
    pub(super) fn arm_run_start_probe(&self) {
        self.agent_watch.lock().probe = Some(Vec::new());
    }

    /// The runs the armed probe's pass found ready to finish. Tests only.
    #[cfg(test)]
    pub(super) fn take_run_start_probe(&self) -> Vec<FinishedRun> {
        self.agent_watch.lock().probe.take().unwrap_or_default()
    }

    /// The seam right after a continuation or fix round put its worker back
    /// to work (the merge lock still held): when armed, one watcher pass runs
    /// here and the runs it would finish are kept for the test.
    #[cfg(test)]
    pub(super) async fn probe_run_start(&self) {
        if self.agent_watch.lock().probe.is_none() {
            return;
        }
        let (_, finished, _, _) =
            tick(&self.records, &self.signals, &self.agent_watch, &self.remote).await;
        if let Some(probe) = self.agent_watch.lock().probe.as_mut() {
            probe.extend(finished);
        }
    }

    /// One pass of the watcher. Tests call it instead of waiting a minute.
    #[cfg(test)]
    pub(super) async fn agent_watch_tick(&self) {
        self.watch_agents_now().await;
    }

    /// One watcher pass now: ask every remote agent worker's host about its
    /// session, look at every registered agent, send the notices that are due,
    /// finish the runs that ended and run the hand-back check, as the watcher
    /// task does each minute. The end-to-end test drives the watch with it.
    pub async fn watch_agents_now(&self) {
        let (_, finished, _, resumed) =
            tick(&self.records, &self.signals, &self.agent_watch, &self.remote).await;
        self.after_agent_watch(&finished, &resumed).await;
    }

    /// What a watcher pass leaves to the runtime: finish the runs that
    /// ended, and, while no Claude Code lead is attached, run the hand-back
    /// check ([`TeamRuntime::hand_back_agent_workers`]): it hands back only
    /// once the lead has been away for the grace period (plan ee73bd2f
    /// decision 1), so a stall alone hands nothing back. A Completed worker
    /// whose agent the pass saw writing again (`resumed`) goes back to work
    /// first ([`TeamRuntime::resume_agent_run_if_active`]).
    async fn after_agent_watch(&self, finished: &[FinishedRun], resumed: &[String]) {
        for worker_id in resumed {
            self.resume_agent_run_if_active(worker_id).await;
        }
        // A session the pass found for a remote worker is saved, so a restart
        // keeps following it (no lock is held here).
        if self.agent_watch.take_discovered() {
            if let Err(error) = self.persist().await {
                eprintln!("team: could not save a remote session the watcher found: {error}");
                self.agent_watch.lock().discovered = true;
            }
        }
        for run in finished {
            self.finish_agent_run(run).await;
        }
        if !self.external_lead_attached() {
            if let Err(error) = self.hand_back_agent_workers().await {
                eprintln!("team: could not hand back agent workers: {error}");
            }
        }
    }

    /// Finish the worker of an agent run that ended, as `team_agent_done`
    /// would, with the agent's last message as its report. A failure is
    /// logged and tried again on the next pass.
    pub(super) async fn finish_agent_run(&self, run: &FinishedRun) {
        if let Err(error) = self.auto_finish_agent(run).await {
            eprintln!(
                "team: could not finish {} after its Claude Code agent ended: {error}",
                run.worker_id
            );
            self.agent_watch.retry_finish(run);
        }
    }

    /// Before a review or merge links audit `reviewer_id` (plan 7f1db4c0):
    /// when it is a Claude Code audit still Working with its agent
    /// registered, look at that agent now, as the next watcher pass would,
    /// and finish the run if the agent already ended, with its one finished
    /// notice. A later pass finds the run handled and sends nothing again.
    /// An agent still at work, a Mnemo-model audit and any other worker are
    /// left as they are. The caller holds no lock: the look takes the
    /// records lock and the finish the merge lock.
    pub(super) async fn finish_ended_audit_agent(&self, reviewer_id: &str) {
        let audit = self
            .records
            .lock()
            .await
            .iter()
            .find(|worker| {
                worker.id == reviewer_id
                    && worker.kind == "audit"
                    && worker.status == WorkerStatus::Working
                    && worker.claude_agent.is_some()
                    && worker.claude_agent_id.is_some()
            })
            .cloned();
        let Some(audit) = audit else {
            return;
        };
        let (run, _stalled) =
            look_worker(&self.records, &self.signals, &self.agent_watch, &audit).await;
        if let Some(run) = run {
            self.finish_agent_run(&run).await;
        }
    }

    /// Follow an agent worker the lead continued after Mnemo closed its run
    /// (plan e9cc916d decision 1): when `worker_id` is a local, non-audit agent
    /// worker in Completed whose agent wrote an assistant record past
    /// `claude_agent_closed_at`, move it back to Working (Fixing while a fix
    /// round is open) with the close point as its run floor, as `team_message`
    /// does for an idle worker but without an inbox entry. Re-checked under
    /// the merge lock (same agent, still Completed, same turn count), so an
    /// auto-finish in flight is never undone. Returns whether it moved the
    /// worker. The caller holds no lock.
    pub(super) async fn resume_agent_run_if_active(&self, worker_id: &str) -> bool {
        let Ok(seen) = self.worker(worker_id).await else {
            return false;
        };
        if !follows_closed_run(&seen) || seen.status != WorkerStatus::Completed {
            return false;
        }
        if self.agent_view(&seen).await.is_none() || !self.agent_watch.wrote_after_close(&seen) {
            return false;
        }
        let guard = self.merge_lock.lock().await;
        let moved = {
            let mut records = self.records.lock().await;
            match records.iter_mut().find(|record| record.id == worker_id) {
                Some(record)
                    if follows_closed_run(record)
                        && record.status == WorkerStatus::Completed
                        && record.claude_agent_id == seen.claude_agent_id
                        && record.turns == seen.turns
                        && record.claude_agent_closed_at == seen.claude_agent_closed_at =>
                {
                    let floor = record.claude_agent_closed_at;
                    if let Some(at) = floor {
                        self.agent_watch.note_run_start_at(record, phase3::now_ms(), at);
                    }
                    agent_back_to_work(record, floor);
                    true
                }
                _ => false,
            }
        };
        if !moved {
            return false;
        }
        if let Err(error) = self.persist().await {
            eprintln!("team: could not save {worker_id} after its Claude Code agent resumed: {error}");
        }
        drop(guard);
        let _ = self.signals.send(BoardSignal::Changed);
        self.ensure_agent_watch().await;
        true
    }

    /// The refusal checks, review and merge give an agent worker whose agent
    /// has not finished ([`unfinished_agent_error`]), naming a background
    /// command the agent waits on when a look at its transcript finds one.
    pub(super) fn unfinished_agent_refusal(&self, worker: &WorkerRecord) -> Option<String> {
        let refusal = unfinished_agent_error(worker, false)?;
        let waiting = look(&self.agent_watch, worker, phase3::now_ms())
            .is_some_and(|looked| looked.view.waiting_on_background);
        if waiting {
            unfinished_agent_error(worker, true)
        } else {
            Some(refusal)
        }
    }
}

/// A local, non-audit agent worker whose run Mnemo closed and that is not back
/// at work: its agent may still be continued with SendMessage, so the watcher
/// keeps reading its transcript (plan e9cc916d decisions 4-5). Only Completed
/// ones resume; InReview and Conflict ones get a notice instead.
fn follows_closed_run(worker: &WorkerRecord) -> bool {
    worker.claude_agent.is_some()
        && worker.claude_agent_id.is_some()
        && worker.claude_agent_closed_at.is_some()
        && worker.remote.is_none()
        && worker.kind != "audit"
        && matches!(
            worker.status,
            WorkerStatus::Completed | WorkerStatus::InReview | WorkerStatus::Conflict
        )
}

/// A registered agent worker whose agent still owes the lead something.
fn watched(worker: &WorkerRecord) -> bool {
    (worker.claude_agent.is_some()
        && worker.claude_agent_id.is_some()
        && matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing))
        || (runs_as_agent(worker) && worker.remote.is_some())
        || follows_closed_run(worker)
}

/// An agent worker at work, its agent registered or still awaited: the
/// watcher keeps running for it, so the hand-back check also reaches a
/// worker whose agent was never launched.
fn keeps_watch(worker: &WorkerRecord) -> bool {
    (worker.claude_agent.is_some()
        && matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing))
        || follows_closed_run(worker)
}

async fn refresh(
    records: &Arc<Mutex<Vec<WorkerRecord>>>,
    watch: &AgentWatch,
    worker: &WorkerRecord,
) -> Option<AgentView> {
    let looked = look(watch, worker, phase3::now_ms())?;
    let found = looked.found.clone();
    let last = looked.view.last_activity_ms;
    let cost = looked.view.cost.micros;
    {
        let mut records = records.lock().await;
        if let Some(record) = records.iter_mut().find(|record| record.id == worker.id) {
            // Only while it is still the same agent.
            if record.claude_agent_id == worker.claude_agent_id {
                if let Some(path) = found {
                    record.claude_agent_transcript = Some(path);
                }
                if let Some(last) = last {
                    record.touch(last);
                }
                // The agent's whole cost as priced now, replacing the last
                // look's: kept apart from the sessions' `cost_micros`, so a
                // worker that ran both keeps both and no look counts twice.
                record.agent_cost_micros = cost;
            }
        }
    }
    Some(looked.view)
}

/// One pass: look at every watched worker, send the notices that are due.
/// Returns whether the watcher should keep running, the agent runs that
/// ended, for the runtime to finish, whether any agent is stalled, and the
/// Completed workers whose agent writes again, for the runtime to resume.
async fn tick(
    records: &Arc<Mutex<Vec<WorkerRecord>>>,
    signals: &broadcast::Sender<BoardSignal>,
    watch: &AgentWatch,
    remote: &Arc<RemoteWorkers>,
) -> (bool, Vec<FinishedRun>, bool, Vec<String>) {
    // Boxed: the link calls make a large future, and the run-start probe
    // awaits a pass deep inside the resume and message paths.
    Box::pin(watch_remote(records, signals, watch, remote)).await;
    let workers: Vec<WorkerRecord> = records
        .lock()
        .await
        .iter()
        .filter(|worker| watched(worker))
        .cloned()
        .collect();
    if workers.is_empty() {
        // Re-check under the task slot, so a registration racing the exit
        // either keeps this task or finds the slot free. An agent worker
        // still awaiting its agent keeps the task too: its hand-back check
        // runs after each pass.
        let mut inner = watch.lock();
        let again = records.try_lock().map(|r| r.iter().any(keeps_watch)).unwrap_or(true);
        if again {
            return (true, Vec::new(), false, Vec::new());
        }
        inner.task = None;
        return (false, Vec::new(), false, Vec::new());
    }
    let mut finished = Vec::new();
    let mut any_stalled = false;
    let mut resumed = Vec::new();
    for worker in workers {
        if follows_closed_run(&worker) {
            // A closed run is only looked at for a resumed agent: it is never
            // finished or stalled here.
            if refresh(records, watch, &worker).await.is_some() && watch.wrote_after_close(&worker) {
                if worker.status == WorkerStatus::Completed {
                    resumed.push(worker.id.clone());
                } else if watch.take_writing_notice(&worker) {
                    let status = serde_json::to_value(worker.status)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_string))
                        .unwrap_or_default();
                    let _ = signals.send(BoardSignal::Notice {
                        key: format!("agent-writing:{}:{}", worker.id, worker.turns),
                        text: format!(
                            "worker_id={id}\n{id}'s Claude Code agent is writing again while it is {status}; team_message it to continue the run, or stop the agent.",
                            id = worker.id
                        ),
                    });
                }
            }
            continue;
        }
        let (run, stalled) = look_worker(records, signals, watch, &worker).await;
        finished.extend(run);
        any_stalled |= stalled;
    }
    (true, finished, any_stalled, resumed)
}

/// One watched worker's share of a pass ([`tick`]): read its agent's
/// transcript and send the stall notice that is due. Returns the agent run
/// that ended, once per run (worker, agent, turn), for the runtime to finish,
/// and whether the agent is stalled.
async fn look_worker(
    records: &Arc<Mutex<Vec<WorkerRecord>>>,
    signals: &broadcast::Sender<BoardSignal>,
    watch: &AgentWatch,
    worker: &WorkerRecord,
) -> (Option<FinishedRun>, bool) {
    let Some(view) = refresh(records, watch, worker).await else {
        return (None, false);
    };
    let mut finished = None;
    let mut stalled = false;
    let now = phase3::now_ms();
    let mut notice = None;
    // A local agent's hand-back to read its report from, outside the lock.
    let mut handback_from = None;
    {
        let mut inner = watch.lock();
        // A remote worker's host already read the report.
        let remote_report = worker
            .remote
            .is_some()
            .then(|| {
                inner
                    .remote_seen
                    .get(&worker.id)
                    .and_then(|seen| seen.last_text.clone())
            })
            .flatten();
        let Some(observed) = inner.states.get_mut(&worker.id) else {
            return (None, false);
        };
        if view.finished {
            // Once per agent run (worker, agent, turn): the runtime
            // finishes the worker, and the lead gets its finished notice.
            // A continued run counts once its transcript grew past where
            // the run started, even if no pass saw it unfinished.
            let new_run = observed.handled_turns != Some(worker.turns);
            // A remote worker's host reports only the transcript's size.
            let grown = if worker.remote.is_some() {
                observed.run_floor.is_none_or(|floor| observed.offset > floor)
            } else {
                observed.grown()
            };
            if new_run && grown {
                observed.handled_turns = Some(worker.turns);
                // A remote worker's transcript path is the host's, never
                // read here.
                let (transcript, report) = if worker.remote.is_some() {
                    (None, remote_report)
                } else {
                    if observed.handed_back() {
                        handback_from = view.transcript.clone();
                    }
                    (view.transcript.clone(), None)
                };
                finished = Some(FinishedRun {
                    worker_id: worker.id.clone(),
                    agent_id: view.id.clone(),
                    turns: worker.turns,
                    transcript,
                    report,
                });
            }
        } else if view.stalled {
            stalled = true;
            if !observed.stall_noticed {
                observed.stall_noticed = true;
                let last = view.last_activity_ms.unwrap_or(observed.registered_ms);
                let minutes = now.saturating_sub(last) / 60_000;
                notice = Some((
                    format!("agent-stall:{}:{now}", worker.id),
                    format!(
                        "worker_id={id}\n{id}'s Claude Code agent has written nothing for {minutes} minutes; it may have stalled or stopped. Check it, then continue it with SendMessage, or mark the run failed with team_agent_done.",
                        id = worker.id
                    ),
                ));
            }
        } else {
            // Activity resumed: the next silence is a new episode.
            observed.stall_noticed = false;
        }
    }
    if let Some(path) = handback_from {
        // The hand-back's message is the run's report; without one in the
        // file's tail the agent's last message stands in.
        if let Some(run) = finished.as_mut() {
            run.report = agent_log::last_handback_message_of(Path::new(&path));
        }
    }
    if let Some((key, text)) = notice {
        let _ = signals.send(BoardSignal::Notice { key, text });
    }
    (finished, stalled)
}

/// Ask every remote agent worker's host about its Claude Code session
/// (`claude.watch`) and keep the answer for [`look`]. The first session found
/// for a worker that has none becomes its agent (`claude_agent_id`, with the
/// host's transcript path). A failed call keeps the earlier answer, marked
/// failed; a worker whose host is away is not asked. The link is never called
/// while the watch's mutex or the records lock is held.
async fn watch_remote(
    records: &Arc<Mutex<Vec<WorkerRecord>>>,
    signals: &broadcast::Sender<BoardSignal>,
    watch: &AgentWatch,
    remote: &Arc<RemoteWorkers>,
) {
    let workers: Vec<WorkerRecord> = records
        .lock()
        .await
        .iter()
        .filter(|worker| runs_as_agent(worker) && worker.remote.is_some())
        .cloned()
        .collect();
    for worker in workers {
        let Some(checkout) = worker.remote.clone() else {
            continue;
        };
        if checkout.offline_since_ms.is_some() {
            continue;
        }
        let request = ClaudeWatch {
            checkout: checkout.checkout.clone(),
            worker_id: worker.id.clone(),
            branch: worker.branch.clone(),
            since_ms: u64::try_from(agent_since_ms(&worker)).unwrap_or(u64::MAX),
            session: worker.claude_agent_id.clone(),
        };
        let params = serde_json::to_value(&request).unwrap_or(Value::Null);
        let answer = remote
            .call_node(&checkout, CLAUDE_WATCH, params, mnemo::remote::hub::CALL_TIMEOUT)
            .await
            .and_then(|value| {
                serde_json::from_value::<ClaudeWatchAnswer>(value)
                    .map_err(|error| format!("{CLAUDE_WATCH}: {error}"))
            });
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => {
                eprintln!(
                    "team: could not ask host '{}' about {}'s Claude Code session: {error}",
                    checkout.node_name, worker.id
                );
                watch
                    .lock()
                    .remote_seen
                    .entry(worker.id.clone())
                    .or_default()
                    .failed = true;
                continue;
            }
        };
        // Applied only while the record is still the one asked about: a new
        // session registered meanwhile starts over.
        let mut discovered = false;
        let current = {
            let mut records = records.lock().await;
            match records.iter_mut().find(|record| record.id == worker.id) {
                Some(record)
                    if record.claude_session == worker.claude_session
                        && record.remote.is_some()
                        && runs_as_agent(record) =>
                {
                    match (&record.claude_agent_id, &answer.session) {
                        (None, Some(session)) if worker.claude_agent_id.is_none() => {
                            record.claude_agent_id = Some(session.clone());
                            record.claude_agent_transcript = answer.transcript.clone();
                            record.claude_agent_run_floor = None;
                            discovered = true;
                            true
                        }
                        (known, _) => *known == worker.claude_agent_id,
                    }
                }
                _ => false,
            }
        };
        if !current {
            continue;
        }
        let mut inner = watch.lock();
        inner.discovered |= discovered;
        inner.remote_seen.insert(
            worker.id.clone(),
            RemoteSeen {
                session: answer.session.clone(),
                transcript: answer.transcript.clone(),
                size: answer.size,
                last_activity_ms: answer.last_activity_ms,
                tool_calls: answer.tool_calls,
                tokens: answer.tokens,
                usage_by_model: answer.usage_by_model.clone(),
                started_ms: answer.started_ms,
                turn_ended: answer.turn_ended,
                last_text: answer.last_text.clone(),
                failed: false,
            },
        );
        drop(inner);
        if discovered && answer.matches > 1 {
            let id = &worker.id;
            let _ = signals.send(BoardSignal::Notice {
                key: format!("remote-sessions:{id}:{}", phase3::now_ms()),
                text: format!(
                    "worker_id={id}\nMore than one Claude Code session on host {} names {id}; Mnemo follows the newest.",
                    checkout.node_name
                ),
            });
        }
    }
}

/// Makes every progress notice key unique, so two notes in one millisecond
/// both reach the lead.
static PROGRESS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The clock progress notes are stamped with. Tests pin it (non-zero) to
/// post two notes in the same millisecond.
#[cfg(test)]
pub(super) static PROGRESS_CLOCK_FIXED: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn progress_now() -> u128 {
    #[cfg(test)]
    {
        let fixed = PROGRESS_CLOCK_FIXED.load(std::sync::atomic::Ordering::SeqCst);
        if fixed != 0 {
            return u128::from(fixed);
        }
    }
    phase3::now_ms()
}

/// The longest progress note, in characters.
const PROGRESS_NOTE_CHARS: usize = 500;

/// Whether `worker` runs as a Claude Code agent right now: an agent worker in
/// Working or Fixing, launched or still waiting for its launch.
pub(crate) fn runs_as_agent(worker: &WorkerRecord) -> bool {
    worker.claude_agent.is_some()
        && matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing)
}

/// An agent worker whose agent has not been launched yet: it runs as a
/// Claude Code agent, is Working or Fixing in a checkout, and has no agent
/// registered. The WorktreeCreate hook hands the next isolated agent to it,
/// so at most one may exist at a time (plan 4d920eec decision 4).
pub(super) fn waits_for_agent(worker: &WorkerRecord) -> bool {
    runs_as_agent(worker)
        && worker.claude_agent_id.is_none()
        && !worker.worktree.as_os_str().is_empty()
}

/// A waiting agent worker whose agent the WorktreeCreate hook can still hand a
/// checkout to: a local one. A remote agent worker's session is started on its
/// host, where no hook runs and no launch token exists, so it never blocks the
/// next local launch (phase 4).
pub(super) fn waits_for_local_agent(worker: &WorkerRecord) -> bool {
    waits_for_agent(worker) && worker.remote.is_none()
}

/// The phase of a Claude Code agent worker that `team_status` and the
/// window show (derived, never stored): `awaiting_launch` until its agent is
/// launched, then `running`, `stalled` or `finished` from the agent's
/// transcript while the worker still works. `None` for a worker that is not
/// an agent worker, or one that no longer works.
///
/// A read-back agent worker whose question turn closed and whose lead has not
/// answered yet is `waiting_on_lead` (plan e9cc916d decision 8).
pub(super) fn agent_phase(worker: &WorkerRecord, view: Option<&AgentView>) -> Option<&'static str> {
    worker.claude_agent.as_ref()?;
    if waits_for_agent(worker) {
        return Some("awaiting_launch");
    }
    if waits_on_lead(worker) {
        return Some("waiting_on_lead");
    }
    if worker.claude_agent_id.is_none()
        || !matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing)
    {
        return None;
    }
    let view = view?;
    Some(if view.finished {
        "finished"
    } else if view.stalled {
        "stalled"
    } else {
        "running"
    })
}

/// A read-back agent worker whose run that just closed was its question turn
/// (its first), before the lead or the user answered: no inbox entry comes
/// from anyone but Mnemo (the rule `nudge::message_can_show_drift` uses).
pub(super) fn waits_on_lead(worker: &WorkerRecord) -> bool {
    worker.claude_agent.is_some()
        && worker.claude_agent_id.is_some()
        && worker.kind != "audit"
        && worker.read_back
        && worker.status == WorkerStatus::Completed
        && worker.turns == 1
        && worker
            .inbox
            .iter()
            .all(|entry| entry.sender == MessageSender::Mnemo)
}

/// Why an agent worker was handed back to Mnemo.
pub(super) const HANDED_BACK_REASON: &str =
    "Its Claude Code lead was away longer than the hand-back grace period ([routing] agent_hand_back_minutes) while its agent was not launched or had stalled.";

/// Whether the lead has been away long enough for a hand-back (plan
/// ee73bd2f decision 1): `away_since_ms` is when the external lead left
/// (`None` while one is attached), `grace_ms` the grace period. A grace of 0
/// hands back as soon as the lead is gone.
pub(super) fn hand_back_grace_passed(away_since_ms: Option<u64>, now_ms: u64, grace_ms: u64) -> bool {
    away_since_ms.is_some_and(|since| now_ms.saturating_sub(since) >= grace_ms)
}

/// Whether an absent lead's agent worker is due for a hand-back: its agent
/// was never launched, or it stalled. A running agent may still write its
/// transcript, so it stays.
pub(super) fn hand_back_due(worker: &WorkerRecord, view: Option<&AgentView>) -> bool {
    matches!(
        agent_phase(worker, view),
        Some("awaiting_launch") | Some("stalled")
    )
}

/// Make an agent worker an ordinary interrupted Mnemo worker: it no longer
/// runs as a Claude Code agent, and says why. What it was is kept in
/// `handed_back`, so `team_agent_started` can restore it while no Mnemo
/// model has run on it. Record, branch, checkout, commits, findings and
/// review history stay.
pub(super) fn hand_back(worker: &mut WorkerRecord, at_ms: u64) {
    if let Some(agent) = worker.claude_agent.take() {
        worker.handed_back = Some(HandedBack {
            at_ms,
            claude_agent: agent,
            claude_agent_effort: worker.claude_agent_effort.clone(),
            status: worker.status,
        });
    }
    worker.claude_agent_effort = None;
    worker.claude_agent_id = None;
    worker.claude_agent_transcript = None;
    worker.claude_agent_run_floor = None;
    worker.claude_agent_closed_at = None;
    worker.compacting = false;
    worker.status = WorkerStatus::Interrupted;
    worker.error = Some(HANDED_BACK_REASON.to_string());
}

/// Whether a worker's checkout has uncommitted changes: tracked or
/// untracked, ignored files excluded (the pool check's rule). A checkout
/// Git cannot read counts as dirty, which only ever refuses a takeover; a
/// worker without a checkout has nothing to overwrite.
pub(super) async fn checkout_dirty(git: &dyn Git, worktree: &Path) -> bool {
    if worktree.as_os_str().is_empty() || !worktree.is_dir() {
        return false;
    }
    match git.status(worktree, Untracked::All).await {
        Ok(status) => !status.is_empty(),
        Err(_) => true,
    }
}

impl TeamRuntime {
    /// Whether a worker's checkout has uncommitted changes: [`checkout_dirty`]
    /// for a local worker; for a worker on a host, the node checkout's own
    /// `git status` (`repo.tip`'s dirty list). A host that cannot answer counts
    /// as dirty, which only ever refuses a takeover.
    ///
    /// Boxed: the resume paths that ask this already run on deep futures.
    pub(super) fn worker_checkout_dirty<'a>(&'a self, worker: &'a WorkerRecord) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match worker.remote.as_ref() {
                Some(remote) => match self.remote.node_tip(remote).await {
                    Ok(tip) => !tip.dirty.is_empty(),
                    Err(_) => true,
                },
                None => checkout_dirty(&*self.git, &worker.worktree).await,
            }
        })
    }
}

/// Where a worker's checkout is, as the hand-back notices name it: the hub
/// checkout, or for a worker on a host the node checkout and the host (whose
/// own `git status` the dirty flag comes from).
fn checkout_label(worker: &WorkerRecord) -> String {
    match worker.remote.as_ref() {
        Some(remote) => format!("{} on host {}", remote.path, remote.node_name),
        None => worker.worktree.display().to_string(),
    }
}

/// The ways to continue a handed-back worker, as the notices name them.
fn handed_back_recovery(worker_id: &str) -> String {
    format!(
        "To continue it:\n- team_agent_started (worker_id={worker_id}, agent_id=<the agent's id>) reclaims it with an agent you launched for it;\n- team_resume (worker_id={worker_id}, tier=<a tier that runs as a Claude Code agent>, claude_agent: true) starts a fresh agent on it;\n- team_resume onto a Mnemo tier runs it on a Mnemo model, which is refused while its checkout has uncommitted changes unless you pass keep_changes: true."
    )
}

/// The notice the next lead gets for a handed-back worker: the worker, its
/// checkout, whether that holds uncommitted changes, and the recovery calls.
pub(super) fn handed_back_notice(worker: &WorkerRecord, dirty: bool) -> String {
    let id = &worker.id;
    let changes = if dirty {
        "has uncommitted changes"
    } else {
        "has no uncommitted changes"
    };
    format!(
        "{TEAM_NOTICE_PREFIX} worker_id={id}\n{id} was handed back from Claude Code: {HANDED_BACK_REASON}\nIts checkout {checkout} {changes}.\n{recovery}",
        checkout = checkout_label(worker),
        recovery = handed_back_recovery(id),
    )
}

/// The refusal (and notice) when a Mnemo model would take over a
/// handed-back worker whose checkout has uncommitted changes (plan ee73bd2f
/// decision 3): a launched agent may still be writing there.
pub(super) fn handed_back_dirty_refusal(worker: &WorkerRecord) -> String {
    let id = &worker.id;
    format!(
        "worker_id={id}\n{id} was handed back from Claude Code and its checkout {checkout} has uncommitted changes, which its Claude Code agent may still be writing: Mnemo does not start a Mnemo model there, so {id} stays interrupted.\n{recovery}",
        checkout = checkout_label(worker),
        recovery = handed_back_recovery(id),
    )
}

/// A launched agent's transcript found for an agent worker that awaits its
/// launch ([`find_launched_agent`]).
pub(super) struct Launched {
    pub(super) agent_id: String,
    pub(super) path: PathBuf,
    /// How many transcripts matched; the newest is the one named.
    pub(super) matches: usize,
}

/// The most bytes read from a transcript while looking for its first user
/// message.
const FIRST_MESSAGE_BYTES: u64 = 1024 * 1024;

/// Whether `path` exists and is no link or junction.
pub(super) fn plain_entry(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| !is_link_or_junction(&meta))
}

/// The text of a user transcript entry's message.
fn user_message_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Whether a user entry is Claude Code's own bookkeeping rather than the
/// prompt: an `isMeta` entry, or one whose text is a system caveat or a
/// command echo (a `<local-command-caveat>`, `<command-name>` or
/// `<system-reminder>` block).
fn meta_user_entry(value: &Value, text: &str) -> bool {
    if value.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let text = text.trim_start();
    text.is_empty()
        || text.starts_with("<local-command-caveat>")
        || text.starts_with("<local-command-stdout>")
        || text.starts_with("<command-name>")
        || text.starts_with("<system-reminder>")
        || text.starts_with("Caveat: The messages below were generated by the user")
}

/// The text of a transcript's first real user message (its prompt), skipping
/// meta and caveat entries ([`meta_user_entry`]), read from at most
/// [`FIRST_MESSAGE_BYTES`].
pub(super) fn first_user_text(path: &Path) -> Option<String> {
    use std::io::{BufRead, Read};
    let file = std::fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file.take(FIRST_MESSAGE_BYTES));
    for line in reader.split(b'\n') {
        let Ok(line) = line else {
            return None;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let Some(message) = value.get("message") else {
            continue;
        };
        let user = message.get("role").and_then(Value::as_str) == Some("user")
            || value.get("type").and_then(Value::as_str) == Some("user");
        if !user {
            continue;
        }
        let text = user_message_text(message);
        if meta_user_entry(&value, &text) {
            continue;
        }
        return Some(text);
    }
    None
}

/// Whether a prompt says the agent runs on `branch`: the phrase
/// `on branch <branch>` (case-insensitive), not followed by more of a
/// branch name. Only this phrase counts (plan ee73bd2f, step 1 audit): a
/// brief routinely names other workers' checkouts and branches ("never
/// touch …"), which must not match.
pub(super) fn prompt_names_branch(text: &str, branch: &str) -> bool {
    let branch = branch.trim();
    if branch.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    let phrase = format!("on branch {}", branch.to_lowercase());
    let mut from = 0;
    while let Some(found) = text[from..].find(&phrase) {
        let end = from + found + phrase.len();
        let continues = text[end..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '/'));
        if !continues {
            return true;
        }
        from = end;
    }
    false
}

/// Look for the agent the lead launched for `worker` (an agent worker that
/// awaits its launch) before handing it back (plan ee73bd2f decision 2):
/// `~/.claude/projects/<slug>/<session>/subagents/agent-<id>.jsonl` files,
/// reached without links and confined to the projects root as
/// [`find_transcript`] requires, written at or after `since_ms` (the
/// worker's dispatch or its last reroute), whose agent is not in `taken`
/// (registered to another worker), and whose first real user message says
/// it runs `on branch <the worker's branch>` ([`prompt_names_branch`]); a
/// prompt that merely mentions the checkout or the branch does not count.
/// The newest match wins.
pub(super) fn find_launched_agent(
    watch: &AgentWatch,
    worker: &WorkerRecord,
    since_ms: u128,
    taken: &[String],
) -> Option<Launched> {
    let root = watch.projects_root()?;
    if worker.branch.trim().is_empty() {
        return None;
    }
    let mut found: Vec<(u128, String, PathBuf)> = Vec::new();
    for slug in std::fs::read_dir(&root).ok()?.flatten() {
        if !plain_entry(&slug.path()) {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(slug.path()) else {
            continue;
        };
        for session in sessions.flatten() {
            let subagents = session.path().join("subagents");
            if !plain_entry(&session.path()) || !plain_entry(&subagents) {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&subagents) else {
                continue;
            };
            for file in files.flatten() {
                let name = file.file_name();
                let Some(agent_id) = name
                    .to_str()
                    .and_then(|name| name.strip_prefix("agent-"))
                    .and_then(|name| name.strip_suffix(".jsonl"))
                else {
                    continue;
                };
                if !valid_agent_id(agent_id) || taken.iter().any(|id| id == agent_id) {
                    continue;
                }
                let Some(path) = confined(&root, &file.path(), agent_id) else {
                    continue;
                };
                let modified = std::fs::metadata(&path)
                    .ok()
                    .and_then(|meta| meta.modified().ok())
                    .map_or(0, epoch_ms);
                if modified < since_ms {
                    continue;
                }
                let Some(text) = first_user_text(&path) else {
                    continue;
                };
                if prompt_names_branch(&text, &worker.branch) {
                    found.push((modified, agent_id.to_string(), path));
                }
            }
        }
    }
    let matches = found.len();
    let (_, agent_id, path) = found.into_iter().max_by_key(|(modified, _, _)| *modified)?;
    Some(Launched {
        agent_id,
        path,
        matches,
    })
}

/// The longest agent report quoted in a finished notice, in characters.
const NOTICE_REPORT_CHARS: usize = 4000;

/// An agent's report cut for a notice; `team_status` with detail has it all.
pub(super) fn clip_report(report: &str) -> String {
    if report.chars().count() <= NOTICE_REPORT_CHARS {
        return report.to_string();
    }
    let kept: String = report.chars().take(NOTICE_REPORT_CHARS).collect();
    format!("{kept}\n[cut: team_status with detail shows the whole report]")
}

/// An agent worker as the agent gate sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentGateWorker {
    pub id: String,
    /// The settled tier it runs on; empty when none is recorded.
    pub tier: String,
    /// Its checkout path; empty before it has one.
    pub worktree: String,
    /// Its `wt/agent-*` branch.
    pub branch: String,
}

/// The agent workers the agent gate decides from
/// ([`TeamRuntime::agent_gate_view`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentGateView {
    /// The agent worker that waits for its agent to be launched.
    pub waiting: Option<AgentGateWorker>,
    /// Every agent worker in Working or Fixing, the waiting one included.
    pub running: Vec<AgentGateWorker>,
}

/// The most agent workers that run (Working or Fixing) at once (plan
/// 4d920eec decision 5). A constant: there is no setting.
pub(super) const AGENT_WORKER_CAP: usize = 3;

impl TeamRuntime {
    /// What the agent gate decides from, read under one records lock and
    /// nothing else (no snapshot, no transcripts), so the PreToolUse hook gets
    /// its answer well inside its timeout: the agent worker that waits for
    /// its agent to be launched, if one does, and every agent worker that runs
    /// (Working or Fixing, the waiting one included).
    pub async fn agent_gate_view(&self) -> AgentGateView {
        let records = self.records.lock().await;
        let gate_worker = |worker: &WorkerRecord| AgentGateWorker {
            id: worker.id.clone(),
            tier: worker.tier.clone().unwrap_or_default(),
            worktree: worker.worktree.to_string_lossy().into_owned(),
            branch: worker.branch.clone(),
        };
        AgentGateView {
            waiting: records
                .iter()
                .find(|worker| waits_for_local_agent(worker))
                .map(gate_worker),
            running: records
                .iter()
                .filter(|worker| runs_as_agent(worker))
                .map(gate_worker)
                .collect(),
        }
    }

    /// The agent gate's one-time launch approval: the running agent worker
    /// (Working or Fixing) whose launch token `prompt` carries, with that
    /// token cleared under the same records lock, so a handed-out prompt
    /// runs without a permission prompt exactly once. Returns the worker's id
    /// and settled tier, or `None` when the prompt carries no live token.
    pub async fn take_launch_token(&self, prompt: &str) -> Option<(String, String)> {
        let taken = {
            let mut records = self.records.lock().await;
            records
                .iter_mut()
                .filter(|worker| runs_as_agent(worker))
                .find(|worker| {
                    worker
                        .launch_token
                        .as_deref()
                        .is_some_and(|token| !token.is_empty() && prompt.contains(token))
                })
                .map(|worker| {
                    worker.launch_token = None;
                    (worker.id.clone(), worker.tier.clone().unwrap_or_default())
                })
        };
        if taken.is_some() {
            // A failed save is retried by the next save; the token is spent
            // in memory either way.
            if let Err(error) =
                save_workers(&self.records, &self.usage, &self.save_lock, &self.persistence).await
            {
                eprintln!("team: could not save a spent launch token: {error}");
            }
        }
        taken
    }

    /// Give `worker_id` a fresh launch token for the next launch prompt Mnemo
    /// hands the lead (a continuation with no registered agent), replacing
    /// any earlier one, and return it.
    pub(super) async fn issue_launch_token(&self, worker_id: &str) -> Result<String, String> {
        let token = fresh_launch_token();
        self.update_worker(worker_id, |worker| {
            worker.launch_token = Some(token.clone());
        })
        .await;
        self.persist().await?;
        Ok(token)
    }

    /// Why another agent worker may not start now, if it may not (plan
    /// 4d920eec decisions 4-5): one already waits for its agent, so the next
    /// isolated launch could be handed the wrong checkout, or
    /// [`AGENT_WORKER_CAP`] agent workers already run. `except` is the worker
    /// being started or moved, which never counts against itself.
    ///
    /// A local start checks the waiting worker too; [`agent_launch_refusal_for`]
    /// says why a remote start does not.
    pub(super) async fn agent_launch_refusal(&self, except: Option<&str>) -> Option<String> {
        self.agent_launch_refusal_for(except, false).await
    }

    /// [`agent_launch_refusal`] for a worker starting on a host: no
    /// WorktreeCreate hook runs there, so a waiting local agent worker cannot
    /// be handed the remote session's checkout, and only the cap applies.
    /// Remote agent workers count against the cap like local ones.
    ///
    /// [`agent_refusal_retry_hint`] tells the two refusals apart by the phrase
    /// "is waiting for its agent" in the waiting refusal: keep it in that text
    /// (and out of the cap text) when either changes.
    pub(super) async fn agent_launch_refusal_for(
        &self,
        except: Option<&str>,
        remote: bool,
    ) -> Option<String> {
        let records = self.records.lock().await;
        let others = || {
            records
                .iter()
                .filter(move |worker| Some(worker.id.as_str()) != except)
        };
        if !remote {
            if let Some(waiting) = others().find(|worker| waits_for_local_agent(worker)) {
                return Some(format!(
                    "{} is waiting for its agent: launch it (Agent with isolation \"worktree\") before dispatching another agent step.",
                    waiting.id
                ));
            }
        }
        let running: Vec<&str> = others()
            .filter(|worker| runs_as_agent(worker))
            .map(|worker| worker.id.as_str())
            .collect();
        (running.len() >= AGENT_WORKER_CAP).then(|| {
            format!(
                "{AGENT_WORKER_CAP} Claude Code agent workers are already running ({}); wait for one to finish (Mnemo finishes it when its agent ends) before starting another.",
                running.join(", ")
            )
        })
    }
}

/// What the lead can do about an [`agent_launch_refusal_for`] refusal, for a
/// dispatch that failed its worker over it: wait for the waiting worker's
/// launch, or for a running agent worker to finish (the cap). It tells them
/// apart by the literal "is waiting for its agent", which only the waiting
/// refusal contains.
pub(super) fn agent_refusal_retry_hint(refusal: &str) -> &'static str {
    if refusal.contains("is waiting for its agent") {
        "retry with the same worker ID once the waiting worker is launched"
    } else {
        "retry with the same worker ID when an agent worker finishes"
    }
}

/// A handed-back worker `team_agent_started` may reclaim: Interrupted, with
/// the hand-back still on record (no Mnemo model has run on it since).
fn reclaimable(worker: &WorkerRecord) -> bool {
    worker.claude_agent.is_none()
        && worker.handed_back.is_some()
        && worker.status == WorkerStatus::Interrupted
}

/// An agent worker whose run Mnemo closed that `team_agent_started` continues
/// (plan e9cc916d decision 7): Completed, InReview or Conflict, never an audit.
fn continuable(worker: &WorkerRecord) -> bool {
    worker.claude_agent.is_some()
        && worker.kind != "audit"
        && matches!(
            worker.status,
            WorkerStatus::Completed | WorkerStatus::InReview | WorkerStatus::Conflict
        )
}

/// The agent workers `team_agent_started` and `team_progress` accept.
fn agent_worker_in_work(worker: &WorkerRecord, tool: &str) -> Result<(), String> {
    if worker.claude_agent.is_none() {
        return Err(format!(
            "{} does not run as a Claude Code agent (it never did, or a Mnemo model has run on it since it was handed back): {tool} only serves agent workers",
            worker.id
        ));
    }
    if !matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing) {
        return Err(format!(
            "{} is not Working or Fixing: {tool} needs a running agent worker",
            worker.id
        ));
    }
    Ok(())
}

impl TeamRuntime {
    /// `team_agent_started`: register the Claude Code agent the lead
    /// launched for a worker, so Mnemo can follow its transcript. Returns
    /// the worker and the sentence the lead reads.
    ///
    /// An audit's agent is refused here (plan c0387e12): only the gated
    /// WorktreeCreate claim registers it ([`Self::claim_agent_checkout`]).
    pub(super) async fn agent_started(
        &self,
        worker_id: &str,
        agent_id: &str,
        transcript_path: Option<&str>,
    ) -> Result<(WorkerRecord, String), String> {
        if self.is_audit_worker(worker_id).await {
            return Err(super::audit::audit_agent_started_refusal(worker_id));
        }
        self.register_agent(worker_id, agent_id, transcript_path).await
    }

    /// The registration behind [`Self::agent_started`], for any agent worker.
    async fn register_agent(
        &self,
        worker_id: &str,
        agent_id: &str,
        transcript_path: Option<&str>,
    ) -> Result<(WorkerRecord, String), String> {
        let agent_id = agent_id.trim();
        if !valid_agent_id(agent_id) {
            return Err(
                "team_agent_started requires the agent's id: letters, digits, '-' or '_'"
                    .to_string(),
            );
        }
        let worker = self.worker(worker_id).await?;
        // A handed-back worker no Mnemo model has run on since is reclaimed
        // (plan ee73bd2f decision 4): the lead launched its agent after all.
        // Under the merge lock, so no resume starts a Mnemo session on it
        // meanwhile; no other caller of this holds that lock for such a
        // worker (they register a worker that awaits its agent).
        // A worker whose run Mnemo closed is continued the same way (plan
        // e9cc916d decision 7): the lead resumed its agent, or launched another.
        let reclaim_guard = if reclaimable(&worker) || continuable(&worker) {
            Some(self.merge_lock.lock().await)
        } else {
            agent_worker_in_work(&worker, "team_agent_started")?;
            None
        };
        if worker.remote.is_some() {
            return self
                .remote_session_started(worker_id, agent_id, reclaim_guard)
                .await;
        }
        let search = find_transcript(&self.agent_watch, agent_id, transcript_path);
        let transcript = search.path;
        let mut restored = false;
        let mut continued = false;
        // `same_agent`: the same agent continued, so its transcript and
        // reading state stay.
        let (followed, same_agent) = {
            let mut records = self.records.lock().await;
            let Some(record) = records.iter_mut().find(|record| record.id == worker_id) else {
                return Err(format!("unknown worker '{worker_id}'"));
            };
            if reclaim_guard.is_some() {
                if continuable(record) {
                    continued = true;
                } else {
                    // Re-checked under the lock: a Mnemo session may have started.
                    if !reclaimable(record) {
                        agent_worker_in_work(record, "team_agent_started")?;
                    }
                    if let Some(handed) = record.handed_back.take() {
                        record.claude_agent = Some(handed.claude_agent);
                        record.claude_agent_effort = handed.claude_agent_effort;
                        record.status = handed.status;
                        record.error = None;
                        restored = true;
                    }
                }
            }
            // The agent already registered, registered again (also after a
            // resume put the worker back to work): its run floor, close point
            // and reading state stay.
            let same_agent = record.claude_agent_id.as_deref() == Some(agent_id);
            record.claude_agent_id = Some(agent_id.to_string());
            if record.kind == "audit" {
                // An audit's launch prompt is spent with its first claim, in
                // this same mutation: no agent gate call can see the token
                // live once the agent is registered (plan 5e5ca83b).
                record.launch_token = None;
            }
            let now = phase3::now_ms();
            if same_agent && !continued {
                if transcript.is_some() {
                    record.claude_agent_transcript = transcript.clone();
                }
            } else if same_agent {
                if transcript.is_some() {
                    record.claude_agent_transcript = transcript.clone();
                }
                // The new run starts where Mnemo closed the previous one, so
                // what the agent wrote since counts for it.
                let floor = self.agent_watch.note_next_run_start(record, now);
                agent_back_to_work(record, floor);
            } else {
                record.claude_agent_transcript = transcript.clone();
                // A new agent has a new transcript: no run floor yet.
                record.claude_agent_run_floor = None;
                record.claude_agent_closed_at = None;
                if continued {
                    agent_back_to_work(record, None);
                }
            }
            // The launch is activity: an agent whose transcript never shows
            // up stalls ten minutes from now, also across a restart. The
            // agent registered again (by the WorktreeCreate claim or the
            // launch sweep first) changes nothing.
            if !same_agent || continued || restored {
                record.touch(now);
            }
            (record.claude_agent_transcript.clone(), same_agent)
        };
        if !same_agent {
            // A new registration reads its transcript from the start.
            self.agent_watch.forget(worker_id);
        }
        save_workers(
            &self.records,
            &self.usage,
            &self.save_lock,
            &self.persistence,
        )
        .await?;
        self.ensure_agent_watch().await;
        let ignored = if search.ignored_given {
            "The transcript_path you gave was ignored: only agent-<agent_id>.jsonl under ~/.claude/projects, reached without links, is accepted. "
        } else {
            ""
        };
        let registered = if restored {
            format!(
                "Restored {worker_id} as a Claude Code agent worker and registered agent {agent_id}"
            )
        } else if continued {
            format!("Continued {worker_id} with agent {agent_id}")
        } else if same_agent {
            format!("Claude Code agent {agent_id} is already registered for {worker_id}")
        } else {
            format!("Registered Claude Code agent {agent_id} for {worker_id}")
        };
        let text = match &followed {
            Some(path) => format!("{ignored}{registered}; Mnemo follows its transcript {path}."),
            None => format!(
                "{ignored}{registered}; its transcript was not found yet, so Mnemo keeps looking for it under ~/.claude/projects."
            ),
        };
        drop(reclaim_guard);
        if restored || continued {
            let _ = self.signals.send(BoardSignal::Changed);
        }
        let worker = self.worker(worker_id).await?;
        // An agent that landed in a worktree of Claude Code's own instead of
        // the pool (bug 471525a2) is named, with what Mnemo does about it.
        let text = format!(
            "{text}{}",
            super::fallback_worktree::started_outside_pool_note(&worker)
        );
        Ok((worker, text))
    }

    /// [`Self::agent_started`] for a worker on a host (plan 5e64ccd5): the id is
    /// the Claude Code session the lead started there over SSH, kept in
    /// `claude_session` as the handle the lead continues it by. The transcript
    /// is the host's to find: the watcher sets `claude_agent_id` and its path
    /// from `claude.watch`. A session other than the one on record starts the
    /// following over. `reclaim_guard` is the merge lock a reclaim holds.
    async fn remote_session_started(
        &self,
        worker_id: &str,
        session: &str,
        reclaim_guard: Option<tokio::sync::MutexGuard<'_, ()>>,
    ) -> Result<(WorkerRecord, String), String> {
        let mut restored = false;
        let mut replaced = false;
        let mut continued = false;
        let node = {
            let mut records = self.records.lock().await;
            let Some(record) = records.iter_mut().find(|record| record.id == worker_id) else {
                return Err(format!("unknown worker '{worker_id}'"));
            };
            if reclaim_guard.is_some() {
                if continuable(record) {
                    continued = true;
                } else {
                    // Re-checked under the lock: a Mnemo session may have started.
                    if !reclaimable(record) {
                        agent_worker_in_work(record, "team_agent_started")?;
                    }
                    if let Some(handed) = record.handed_back.take() {
                        record.claude_agent = Some(handed.claude_agent);
                        record.claude_agent_effort = handed.claude_agent_effort;
                        record.status = handed.status;
                        record.error = None;
                        restored = true;
                    }
                }
            }
            if record
                .claude_session
                .as_deref()
                .is_some_and(|known| known != session)
            {
                // Another session: its transcript is found afresh.
                record.claude_agent_id = None;
                record.claude_agent_transcript = None;
                record.claude_agent_run_floor = None;
                record.claude_agent_closed_at = None;
                replaced = true;
            }
            let now = phase3::now_ms();
            if continued {
                // Continued after Mnemo closed its run (plan e9cc916d decision
                // 7): the same session's new run starts at the close point.
                let floor = match (replaced, record.claude_agent_closed_at) {
                    (true, _) => None,
                    (false, Some(at)) => self.agent_watch.note_run_start_at(record, now, at),
                    (false, None) => self.agent_watch.note_run_start(record, now),
                };
                agent_back_to_work(record, floor);
            }
            record.claude_session = Some(session.to_string());
            record.touch(now);
            record
                .remote
                .as_ref()
                .map(|remote| remote.node_name.clone())
                .unwrap_or_default()
        };
        if replaced {
            self.agent_watch.forget(worker_id);
        }
        save_workers(
            &self.records,
            &self.usage,
            &self.save_lock,
            &self.persistence,
        )
        .await?;
        self.ensure_agent_watch().await;
        let text = if restored {
            format!(
                "Restored {worker_id} as a Claude Code agent worker and registered session {session}; Mnemo follows its transcript on host {node}."
            )
        } else if continued {
            format!(
                "Continued {worker_id} with session {session}; Mnemo follows its transcript on host {node}."
            )
        } else {
            format!(
                "Registered Claude Code session {session} for {worker_id}; Mnemo follows its transcript on host {node}."
            )
        };
        drop(reclaim_guard);
        if restored || continued {
            let _ = self.signals.send(BoardSignal::Changed);
        }
        let worker = self.worker(worker_id).await?;
        Ok((worker, text))
    }

    /// The worktree Claude Code's WorktreeCreate hook hands an agent launched
    /// with isolation "worktree" (plan 4d920eec decision 3): the pool
    /// checkout of the one agent worker that waits for its agent (Working or
    /// Fixing, with no agent registered yet), with the agent registered as
    /// `team_agent_started` would. `name` is the hook's worktree name,
    /// `agent-<agent id>`; `transcript_path` is the lead session's
    /// transcript, beside whose folder Claude Code writes the agent's
    /// (`<session>/subagents/agent-<id>.jsonl`).
    ///
    /// `Ok(Some((worktree, worker_id)))` hands out that checkout; `Ok(None)`
    /// means no agent worker waits, so the agent is not Mnemo work and the
    /// hook makes an ordinary worktree. More than one waiting worker is an
    /// error: the launch could belong to either, and dispatch never lets it
    /// happen.
    pub async fn claim_agent_checkout(
        &self,
        name: &str,
        transcript_path: Option<&str>,
    ) -> Result<Option<(PathBuf, String)>, String> {
        let _guard = self.merge_lock.lock().await;
        let name = name.trim();
        let agent_id = name.strip_prefix("agent-").unwrap_or(name);
        if !valid_agent_id(agent_id) {
            return Ok(None);
        }
        let waiting: Vec<String> = self
            .records
            .lock()
            .await
            .iter()
            .filter(|worker| waits_for_local_agent(worker))
            .map(|worker| worker.id.clone())
            .collect();
        // A pending audit launch approval belongs to this launch; while the
        // audit it names no longer waits, the launch gets neither an
        // ordinary worktree nor another worker's checkout.
        if let Some(audit_id) = self.armed_audit_launch() {
            if !waiting.contains(&audit_id) {
                return Err(super::audit::stale_audit_approval_claim(&audit_id));
            }
        }
        let worker_id = match waiting.as_slice() {
            [] => match self.refused_launch_worker().await {
                Some(worker_id) => worker_id,
                None => return Ok(None),
            },
            [one] => one.clone(),
            many => {
                return Err(format!(
                    "{} agent workers wait for their agent ({}); Mnemo cannot tell which one this agent runs",
                    many.len(),
                    many.join(", ")
                ));
            }
        };
        let guess = transcript_path.and_then(|path| {
            let path = Path::new(path);
            Some(
                path.parent()?
                    .join(path.file_stem()?)
                    .join("subagents")
                    .join(format!("agent-{agent_id}.jsonl")),
            )
        });
        let guess = guess.map(|path| path.to_string_lossy().into_owned());
        // A waiting audit's checkout goes only to the launch the agent gate
        // auto-approved as the read-only audit agent moments ago (plan
        // c0387e12): decided under the merge lock, for the worker chosen.
        let audit = self.is_audit_worker(&worker_id).await;
        if audit && !self.take_audit_launch(&worker_id) {
            return Err(super::audit::unapproved_audit_claim(&worker_id));
        }
        // Registering an audit's agent spends its launch prompt in the same
        // records mutation (see `register_agent`).
        self.register_agent(&worker_id, agent_id, guess.as_deref())
            .await?;
        let worker = self.worker(&worker_id).await?;
        Ok(Some((worker.worktree, worker_id)))
    }

    /// The local agent worker whose registered agent never ran (bug 471525a2):
    /// Claude Code refused that launch after the claim had registered it, so
    /// its transcript does not exist or holds no line. The relaunch gets the
    /// pool instead of a worktree of Claude Code's own. An agent with a
    /// written transcript keeps its pool, so two agents never share one; an
    /// audit is never handed over this way (its launch is gated). `None` when
    /// there is not exactly one such worker.
    async fn refused_launch_worker(&self) -> Option<String> {
        let candidates: Vec<WorkerRecord> = self
            .records
            .lock()
            .await
            .iter()
            .filter(|worker| {
                runs_as_agent(worker)
                    && worker.remote.is_none()
                    && worker.kind != "audit"
                    && worker.claude_agent_id.is_some()
                    && !worker.worktree.as_os_str().is_empty()
            })
            .cloned()
            .collect();
        let mut refused = candidates
            .into_iter()
            .filter(|worker| self.agent_never_ran(worker))
            .map(|worker| worker.id);
        match (refused.next(), refused.next()) {
            (Some(one), None) => Some(one),
            _ => None,
        }
    }

    /// True when the worker's registered agent has written nothing: no
    /// transcript is found for it, or the one found holds no line.
    fn agent_never_ran(&self, worker: &WorkerRecord) -> bool {
        let Some(agent_id) = worker.claude_agent_id.as_deref() else {
            return false;
        };
        let path = worker
            .claude_agent_transcript
            .clone()
            .or_else(|| find_transcript(&self.agent_watch, agent_id, None).path);
        let Some(path) = path else {
            return true;
        };
        // The start of the file is enough: a line anywhere starts there.
        let mut head = Vec::new();
        match std::fs::File::open(&path) {
            Ok(file) => {
                use std::io::Read;
                if file.take(64 * 1024).read_to_end(&mut head).is_err() {
                    return false;
                }
                head.iter().all(u8::is_ascii_whitespace)
            }
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
    }

    /// `team_progress`: a one-line note from a worker's own Claude Code
    /// agent. It lands in the worker's log and reaches the lead as a notice.
    pub(super) async fn agent_progress(
        &self,
        worker_id: &str,
        note: &str,
    ) -> Result<WorkerRecord, String> {
        let note = note.trim();
        if note.is_empty() {
            return Err("team_progress requires a non-empty 'note'".to_string());
        }
        if note.chars().count() > PROGRESS_NOTE_CHARS {
            return Err(format!(
                "team_progress notes are at most {PROGRESS_NOTE_CHARS} characters: send one short line"
            ));
        }
        let worker = self.worker(worker_id).await?;
        agent_worker_in_work(&worker, "team_progress")?;
        let at_ms = progress_now();
        self.update_worker(worker_id, |worker| {
            append_inbox(
                worker,
                InboxEntry {
                    sender: MessageSender::ClaudeAgent,
                    kind: InboxKind::Progress,
                    text: note.to_string(),
                    at_ms,
                },
            );
        })
        .await;
        save_workers(
            &self.records,
            &self.usage,
            &self.save_lock,
            &self.persistence,
        )
        .await?;
        let _ = self.signals.send(BoardSignal::Notice {
            key: format!(
                "progress:{worker_id}:{at_ms}:{}",
                PROGRESS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ),
            text: format!("worker_id={worker_id}\n{worker_id} progress: {note}"),
        });
        self.worker(worker_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixture folder under the workspace's `target/`, never the system temp.
    fn fixture_dir() -> tempfile::TempDir {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join("agent-watch-tests");
        std::fs::create_dir_all(&parent).expect("fixture parent");
        tempfile::tempdir_in(&parent).expect("fixture folder")
    }

    fn assistant_line(id: &str, model: &str, at: &str, block: &str, usage: &str) -> String {
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{at}\",\"message\":{{\"id\":\"{id}\",\"model\":\"{model}\",\"role\":\"assistant\",\"content\":[{block}],\"usage\":{usage}}}}}\n"
        )
    }

    fn read_all(observed: &mut Observed, path: &Path) {
        let len = std::fs::metadata(path).expect("transcript").len();
        read_new(observed, path, len);
    }

    fn epoch(text: &str) -> u128 {
        timestamp_ms(text).expect("a timestamp")
    }

    #[test]
    fn usage_sums_split_by_kind_and_dedupe_by_message_id() {
        crate::mnemo2::test_budget::within_budget_sync("usage_sums_split_by_kind_and_dedupe_by_message_id", move || {
            let dir = fixture_dir();
            let path = dir.path().join("agent-a1.jsonl");
            let usage = "{\"input_tokens\":2,\"output_tokens\":124,\"cache_read_input_tokens\":39675,\"cache_creation_input_tokens\":17402}";
            // One message written as two content-block lines with the same id and
            // usage, as Claude Code writes them, then a tool result.
            let mut text = String::new();
            text.push_str(&assistant_line(
                "msg_1",
                "claude-opus-5-5",
                "2026-11-27T09:43:06.362Z",
                "{\"type\":\"text\",\"text\":\"looking\"}",
                usage,
            ));
            text.push_str(&assistant_line(
                "msg_1",
                "claude-opus-5-5",
                "2026-11-27T09:43:06.900Z",
                "{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":{}}",
                usage,
            ));
            text.push_str("{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"t1\",\"content\":\"ok\"}]}}\n");
            std::fs::write(&path, &text).expect("write");
            let mut observed = Observed::starting("a1", 0, None, None);
            read_all(&mut observed, &path);
            let once = TokenSums {
                input_tokens: 2,
                output_tokens: 124,
                cache_read_tokens: 39_675,
                cache_write_tokens: 17_402,
                cache_write_1h_tokens: 0,
            };
            assert_eq!(observed.usage, once, "the repeated message counts once");
            assert_eq!(observed.tokens, once.total());
            assert_eq!(observed.tool_calls, 1);
            assert_eq!(observed.usage_by_model.len(), 1);
            assert_eq!(observed.usage_by_model["claude-opus-5-5"].all, once);

            // A second message on another model, appended: read incrementally, the
            // first one is not counted again.
            text.push_str(&assistant_line(
                "msg_2",
                "claude-sonnet-5-5",
                "2026-11-27T09:43:08.000Z",
                "{\"type\":\"text\",\"text\":\"done\"}",
                "{\"input_tokens\":1,\"output_tokens\":2,\"cache_read_input_tokens\":3,\"cache_creation_input_tokens\":4}",
            ));
            std::fs::write(&path, &text).expect("append");
            read_all(&mut observed, &path);
            read_all(&mut observed, &path);
            assert_eq!(observed.usage.input_tokens, 3);
            assert_eq!(observed.usage.output_tokens, 126);
            assert_eq!(observed.usage.cache_read_tokens, 39_678);
            assert_eq!(observed.usage.cache_write_tokens, 17_406);
            assert_eq!(observed.usage_by_model["claude-opus-5-5"].all, once);
            assert_eq!(observed.usage_by_model["claude-sonnet-5-5"].all.total(), 10);

            // A fresh reading of the same file (a restart) arrives at the same sums.
            let mut again = Observed::starting("a1", 0, None, None);
            read_all(&mut again, &path);
            assert_eq!(again.usage, observed.usage);
            assert_eq!(again.usage_by_model, observed.usage_by_model);
        });
    }

    #[test]
    fn usage_sums_keep_the_one_hour_cache_writes_apart() {
        crate::mnemo2::test_budget::within_budget_sync("usage_sums_keep_the_one_hour_cache_writes_apart", move || {
            let dir = fixture_dir();
            let path = dir.path().join("agent-a3.jsonl");
            let text = assistant_line(
                "msg_1",
                "claude-opus-5-5",
                "2026-11-27T09:43:06.362Z",
                "{\"type\":\"text\",\"text\":\"ok\"}",
                "{\"input_tokens\":1,\"output_tokens\":1,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":4000,\"cache_creation\":{\"ephemeral_5m_input_tokens\":3000,\"ephemeral_1h_input_tokens\":1000}}",
            );
            std::fs::write(&path, &text).expect("write");
            let mut observed = Observed::starting("a3", 0, None, None);
            read_all(&mut observed, &path);
            assert_eq!(observed.usage.cache_write_tokens, 4_000);
            assert_eq!(observed.usage.cache_write_1h_tokens, 1_000);
            // 1 x 4 + 1 x 20 + 3000 x 5 (5-minute) + 1000 x 8 (1-hour).
            let cost = agent_cost(&observed.usage_by_model, &[]);
            assert_eq!(cost.micros, Some(23_024));
        });
    }

    #[test]
    fn agent_started_ms_is_the_first_line_of_the_current_run() {
        crate::mnemo2::test_budget::within_budget_sync("agent_started_ms_is_the_first_line_of_the_current_run", move || {
            let dir = fixture_dir();
            let path = dir.path().join("agent-a2.jsonl");
            let usage = "{\"input_tokens\":1,\"output_tokens\":1}";
            let mut text = String::from(
                "{\"type\":\"user\",\"timestamp\":\"2026-11-27T09:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":\"do the step\"}}\n",
            );
            text.push_str(&assistant_line(
                "msg_1",
                "claude-opus-5-5",
                "2026-11-27T09:00:05.000Z",
                "{\"type\":\"text\",\"text\":\"done\"}",
                usage,
            ));
            std::fs::write(&path, &text).expect("write");
            let mut observed = Observed::starting("a2", 0, None, None);
            read_all(&mut observed, &path);
            assert_eq!(observed.started_ms, Some(epoch("2026-11-27T09:00:00.000Z")));

            // A continuation: the run floor is the transcript's length then, and
            // the run starts with the first line written past it.
            let floor = text.len() as u64;
            text.push_str("{\"type\":\"user\",\"timestamp\":\"2026-11-27T10:30:00.000Z\",\"message\":{\"role\":\"user\",\"content\":\"continue\"}}\n");
            text.push_str(&assistant_line(
                "msg_2",
                "claude-opus-5-5",
                "2026-11-27T10:30:09.000Z",
                "{\"type\":\"text\",\"text\":\"more\"}",
                usage,
            ));
            std::fs::write(&path, &text).expect("append");
            let second_run = Some(epoch("2026-11-27T10:30:00.000Z"));
            // After a restart: a fresh reading seeded with the record's floor.
            let mut restarted = Observed::starting("a2", 0, Some(floor), None);
            read_all(&mut restarted, &path);
            assert_eq!(restarted.started_ms, second_run);
            // The live reading, as `note_run_start` moves it to the new run.
            observed.run_floor = Some(floor);
            observed.started_ms = None;
            read_all(&mut observed, &path);
            assert_eq!(observed.started_ms, second_run);
        });
    }

    #[test]
    fn usage_below_the_cost_floor_is_not_counted() {
        crate::mnemo2::test_budget::within_budget_sync("usage_below_the_cost_floor_is_not_counted", move || {
            let dir = fixture_dir();
            let path = dir.path().join("agent-a4.jsonl");
            let mut text = assistant_line(
                "msg_earlier",
                "claude-opus-5-5",
                "2026-11-27T09:00:05.000Z",
                "{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":{}}",
                "{\"input_tokens\":1000,\"output_tokens\":2000}",
            );
            // The continuation point: everything up to here is the earlier
            // record's usage.
            let floor = text.len() as u64;
            text.push_str(&assistant_line(
                "msg_after",
                "claude-opus-5-5",
                "2026-11-27T09:00:09.000Z",
                "{\"type\":\"tool_use\",\"id\":\"t2\",\"name\":\"Bash\",\"input\":{}}",
                "{\"input_tokens\":1,\"output_tokens\":2}",
            ));
            std::fs::write(&path, &text).expect("write");
            let mut observed = Observed::starting("a4", 0, None, Some(floor));
            read_all(&mut observed, &path);
            assert_eq!(observed.usage.input_tokens, 1, "the earlier line is not counted");
            assert_eq!(observed.usage.output_tokens, 2);
            assert_eq!(observed.tokens, 3);
            assert_eq!(observed.tool_calls, 1);
            assert_eq!(observed.usage_by_model["claude-opus-5-5"].all.total(), 3);
            // The run's start still follows the run floor, not the cost floor.
            assert_eq!(observed.started_ms, Some(epoch("2026-11-27T09:00:05.000Z")));

            // A message split across the floor (one line below it, one past it,
            // the same id and usage): its usage counts at most once, and the
            // line that names it first is the earlier record's, so nothing is
            // added here. A tool call's own line lies past the floor and does
            // count: the gate is positional.
            let mut split = assistant_line(
                "msg_split",
                "claude-opus-5-5",
                "2026-11-27T09:10:00.000Z",
                "{\"type\":\"text\",\"text\":\"a\"}",
                "{\"input_tokens\":5,\"output_tokens\":7}",
            );
            let split_floor = split.len() as u64;
            split.push_str(&assistant_line(
                "msg_split",
                "claude-opus-5-5",
                "2026-11-27T09:10:00.500Z",
                "{\"type\":\"tool_use\",\"id\":\"t3\",\"name\":\"Bash\",\"input\":{}}",
                "{\"input_tokens\":5,\"output_tokens\":7}",
            ));
            let split_path = dir.path().join("agent-a5.jsonl");
            std::fs::write(&split_path, &split).expect("write");
            let mut across = Observed::starting("a5", 0, None, Some(split_floor));
            read_all(&mut across, &split_path);
            assert_eq!(across.tokens, 0);
            assert_eq!(across.tool_calls, 1);
        });
    }
}

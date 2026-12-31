// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! External lead state: the claim an outside Claude Code session makes on
//! the team over MCP, its notice queue and waiters, and the lead's status.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;

use mnemo::app::plan_board::BoardStatus;
use mnemo::headless::SessionId;

use crate::mnemo2::ledger;
use crate::mnemo2::notice_tag::{NoticeState, TurnTag};
use crate::mnemo2::runtime::{finished_notice, TEAM_NOTICE_PREFIX};

use super::agent_log;
use super::agent_watch::{self, FinishedRun, NO_FINAL_MESSAGE};
use super::lead_tools::TeamLeadStatus;
use super::pump::{save_workers, save_workers_now_locked};
use super::record::{audit_finished, WorkerRecord, WorkerStatus};
use super::{unix_ms, TeamRuntime};

/// How long an attached external lead may go without calling in before it is
/// detached and the in-app lead takes over again.
pub const EXTERNAL_LEAD_IDLE_MS: u64 = 10 * 60 * 1000;

/// The durable-learning nudge appended to external-lead merge and close results.
pub const EXTERNAL_LEAD_MEMORY_REMINDER: &str = "Record durable SPEC:/DECISION:/HOW: learnings with memory_write and supersede stale records with memory_supersede.";

/// The most notices an unread external queue keeps; the oldest are dropped.
const EXTERNAL_QUEUE_CAP: usize = 256;

/// Which search an external lead still owes `plan_create`, per
/// [`TeamRuntime::external_plan_create_missing_recall`]. The server runs the
/// missed search itself and holds the plan as a draft (plan f189c640 D5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingRecall {
    /// No `memory_search` ran since the lead's previous plan.
    MemorySearch,
    /// A `bug_fixing` plan has not searched bug records.
    BugSearch,
}

impl MissingRecall {
    /// The plain refusal that names the missing search, used when running it
    /// on the lead's behalf fails.
    pub fn refusal(self) -> String {
        match self {
            MissingRecall::MemorySearch => {
                "plan_create refused: call memory_search first, then retry plan_create.".to_string()
            }
            MissingRecall::BugSearch => "plan_create refused for kind bug_fixing: call memory_search with record_type \"bug\", then retry plan_create."
                .to_string(),
        }
    }
}

/// The notice body for a Claude Code audit whose agent ended: the
/// adjudication request a Mnemo audit's finish sends, with the agent's
/// report, or on failure that it cannot be linked and how to replace it.
fn audit_agent_done_detail(worker: &WorkerRecord, failed: bool) -> String {
    let target = worker.audit_target.as_deref().unwrap_or("(unknown)");
    let tip = worker.audit_tip.as_deref().unwrap_or("(unknown)");
    let report = worker.report.as_deref().unwrap_or(NO_FINAL_MESSAGE);
    if failed {
        return format!(
            "{} ({}) failed its read-only audit of worker {target} at tip {tip}; it cannot be linked as independent_reviewer_id.\n\nIts report: {}\nDispatch a fresh audit with team_audit_dispatch and a new reviewer_id; team_stop {} clears this one.",
            worker.name,
            worker.id,
            agent_watch::clip_report(report),
            worker.id
        );
    }
    format!(
        "{} ({}) finished its read-only audit of worker {target} at tip {tip}. Adjudicate the audit: record team_review on {target} with independent_reviewer_id='{}' and a written audit_adjudication. Never merge the audit worker itself.\nIts Claude Code agent ended; its last message is the report:\n{}",
        worker.name,
        worker.id,
        worker.id,
        agent_watch::clip_report(report)
    )
}

/// The report of a Claude Code audit failed for changing its checkout: the
/// reason first, then what the agent said.
fn failed_audit_report(violation: &str, report: &str) -> String {
    let violation = format!("Audit failed: {violation}.");
    if report.trim().is_empty() {
        violation
    } else {
        format!("{violation}\n\nThe agent's report (not used):\n{report}")
    }
}

/// The state of an external lead (Claude Code leading over MCP) on one team.
#[derive(Debug, Default)]
pub(super) struct ExternalLead {
    /// When it attached (Unix epoch milliseconds); `None` while detached.
    since_ms: Option<u64>,
    /// When it was released for silence (Unix epoch milliseconds). It has
    /// not left, so the UI still names it; cleared when it attaches again or
    /// really detaches.
    idle_since_ms: Option<u64>,
    /// Notices queued for it, oldest first. The text is exactly what the
    /// in-app lead would have been sent.
    queue: VecDeque<String>,
    /// Notices an external lead never read and the in-app lead could not take
    /// (no session to receive them), and every notice for a lead released for
    /// silence. They wait here, oldest first, for the next external lead (or,
    /// unless a lead is idle, the in-app lead's next notice).
    undelivered: VecDeque<String>,
    /// Helper process ids that made a tool call while the lead was attached.
    /// A named close releases the lead only after the last id has left.
    bridges: std::collections::BTreeSet<String>,
    /// Its last call (MCP, notices or wait), in Unix epoch milliseconds.
    last_activity_ms: u64,
    /// Successful memory searches in the current plan-creation window.
    memory_search_since_plan_create: bool,
    bug_search_since_plan_create: bool,
    /// Waiters currently blocked in [`TeamRuntime::wait_external_notices`].
    waiters: usize,
    /// The Claude Code session that staked this lead, when it named itself
    /// (the Stop hook suggests `wait --session <id>`; Claude Code tells its
    /// MCP servers no session id, so a bare tool call cannot). Kept through
    /// the idle release, so that session's own hooks can re-attach it; a
    /// fresh anonymous claim or a forgotten idle lead clears it.
    session_id: Option<String>,
    /// Since when no external lead has been attached (Unix epoch
    /// milliseconds): set when one detaches or leaves, and at open (there is
    /// no lead at app start); cleared when one attaches. The agent hand-back
    /// waits for the grace period from here (plan ee73bd2f decision 1).
    lead_away_since_ms: Option<u64>,
    /// Current notices dropped over [`EXTERNAL_QUEUE_CAP`] that the lead has
    /// not been told about yet ([`take_dropped_notice`]).
    dropped: usize,
    /// What the notices pushed for this lead announced, oldest first, each
    /// with a rising sequence number ([`announce_key`]). The waiter's
    /// five-minute check compares worker changes against it, so a change a
    /// real notice already carried is not announced a second time.
    announced: VecDeque<(u64, String)>,
    /// The sequence number of the newest `announced` entry.
    announce_seq: u64,
}

/// The most announcements kept.
const ANNOUNCED_CAP: usize = 512;

/// What a notice announces, as `worker|kind|detail`: `finished`, `failed` or
/// `blocked` with the turn (`generation.turns`), `checks` with the 8-character
/// tip, `proof` with `*`. `None` for notices that announce no such change.
fn announce_key(text: &str) -> Option<String> {
    if let Some(tag) = TurnTag::parse(text) {
        return Some(format!(
            "{}|{}|{}.{}",
            tag.worker_id,
            tag.state.as_str(),
            tag.generation,
            tag.turns
        ));
    }
    let word_after = |marker: &str| -> Option<String> {
        let rest = text.split_once(marker)?.1;
        let word: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        (!word.is_empty()).then_some(word)
    };
    if let Some(worker) = word_after("regression proof for ") {
        return Some(format!("{worker}|proof|*"));
    }
    let worker = word_after("ran the checks for ")?;
    let tip = word_after(&format!("checks for {worker} at "))?;
    Some(format!("{worker}|checks|{tip}"))
}

impl ExternalLead {
    fn record_announced(&mut self, key: Option<String>) {
        let Some(key) = key else { return };
        self.announce_seq += 1;
        self.announced.push_back((self.announce_seq, key));
        while self.announced.len() > ANNOUNCED_CAP {
            self.announced.pop_front();
        }
    }
}

/// Keep the queue (`queue` true: the undelivered list, else the attached
/// queue) within [`EXTERNAL_QUEUE_CAP`]: stale tagged notices go first (with
/// `records` at hand), then the oldest, which are counted and logged so the
/// lead is told ([`take_dropped_notice`]).
fn trim_to_cap(state: &mut ExternalLead, undelivered: bool, records: Option<&[WorkerRecord]>) {
    let list = if undelivered {
        &mut state.undelivered
    } else {
        &mut state.queue
    };
    if list.len() <= EXTERNAL_QUEUE_CAP {
        return;
    }
    if let Some(records) = records {
        list.retain(|notice| notice_is_current(notice, records));
    }
    let mut dropped = 0usize;
    while list.len() > EXTERNAL_QUEUE_CAP {
        list.pop_front();
        dropped += 1;
    }
    if dropped > 0 {
        eprintln!(
            "team: the external lead's notice list is full; dropped {dropped} older notice(s)"
        );
        state.dropped = state.dropped.saturating_add(dropped);
    }
}

/// Whether a notice still describes its worker: untagged notices always do.
fn notice_is_current(notice: &str, records: &[WorkerRecord]) -> bool {
    match TurnTag::parse(notice) {
        Some(tag) => records
            .iter()
            .any(|worker| worker.id == tag.worker_id && tag.still_current(worker)),
        None => true,
    }
}

/// The one notice that tells the lead how many older notices were dropped,
/// resetting the count.
fn take_dropped_notice(state: &mut ExternalLead) -> Option<String> {
    let dropped = std::mem::take(&mut state.dropped);
    (dropped > 0).then(|| {
        format!("{TEAM_NOTICE_PREFIX}\n{dropped} older Mnemo notices were dropped; call team_status.")
    })
}

impl ExternalLead {
    /// The state at app start: no lead attached, away since `now_ms`.
    pub(super) fn away_since(now_ms: u64) -> Self {
        Self {
            lead_away_since_ms: Some(now_ms),
            ..Self::default()
        }
    }
}

/// How a [`TeamRuntime::wait_external`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalWaitStatus {
    /// At least one notice was queued.
    Notices,
    /// Nothing arrived before the timeout.
    Timeout,
    /// The external lead detached while waiting (or was not attached).
    Detached,
}

impl ExternalWaitStatus {
    /// The wire name `/lead/wait` reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Notices => "notices",
            Self::Timeout => "timeout",
            Self::Detached => "detached",
        }
    }
}

/// The result of a [`TeamRuntime::wait_external`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalWait {
    /// The drained notices, oldest first (empty unless the status is
    /// [`ExternalWaitStatus::Notices`]).
    pub notices: Vec<String>,
    /// Why the wait ended.
    pub status: ExternalWaitStatus,
}

/// Counts one blocked waiter for as long as it lives, and counts the end of
/// the wait as activity.
struct ExternalWaiter<'a>(&'a TeamRuntime);

impl<'a> ExternalWaiter<'a> {
    fn new(team: &'a TeamRuntime) -> Self {
        let mut state = team.external_state();
        state.waiters += 1;
        state.last_activity_ms = unix_ms();
        drop(state);
        Self(team)
    }
}

impl Drop for ExternalWaiter<'_> {
    fn drop(&mut self) {
        let mut state = self.0.external_state();
        state.waiters = state.waiters.saturating_sub(1);
        state.last_activity_ms = unix_ms();
    }
}

impl TeamRuntime {
    /// Mark the lead non-idle: the merge gate's busy hook, re-armed at
    /// every turn boundary so mid-turn merges stay refused.
    pub fn begin_lead_turn(&self) {
        self.lead_busy.store(true, Ordering::SeqCst);
    }

    /// Mirror the lead session's busy state into the merge gate.
    pub fn set_lead_busy(&self, busy: bool) {
        self.lead_busy.store(busy, Ordering::SeqCst);
    }

    pub(crate) fn lead_is_busy(&self) -> bool {
        self.lead_busy.load(Ordering::SeqCst)
    }

    pub(crate) async fn attach_lead(&self, session_id: SessionId) {
        *self.lead_session.lock().await = Some(session_id);
    }

    pub(crate) async fn lead_is_current(&self, session_id: SessionId) -> bool {
        *self.lead_session.lock().await == Some(session_id)
    }

    fn external_state(&self) -> std::sync::MutexGuard<'_, ExternalLead> {
        self.external.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Make an external lead (Claude Code over MCP) this team's lead: from
    /// now on lead notices queue for it instead of reaching the in-app lead.
    /// Notices a previous external lead never read (and the in-app lead could
    /// not take) are handed to this one. Returns `true` when it was not
    /// attached before. Counts as activity. The claim stays anonymous: a bare
    /// MCP tool call cannot know Claude Code's session id.
    pub fn attach_external_lead(&self) -> bool {
        self.attach_external_lead_as(None)
    }

    /// [`TeamRuntime::attach_external_lead`] naming the Claude Code session
    /// that staked the claim, when the caller knows it: the waiter runs with
    /// `--session <id>` (the Stop hook names it — only a hook knows a session
    /// id). A named claim also names an already-attached lead, so that
    /// session's own hooks can re-attach it after an idle release
    /// ([`TeamRuntime::reattach_idle_external_lead`]); a fresh anonymous
    /// claim clears the name instead, so no session can reach through a hook
    /// for a lead it never staked.
    pub fn attach_external_lead_as(&self, session: Option<&str>) -> bool {
        self.attach_external_lead_locked(session, false)
    }

    /// The attach. With `only_idle_staked` it happens only when the lead is
    /// idle-released and `session` staked it, checked under the same lock as
    /// the attach, so a release or another claim cannot land in between.
    fn attach_external_lead_locked(&self, session: Option<&str>, only_idle_staked: bool) -> bool {
        let named = session.map(str::trim).filter(|session| !session.is_empty());
        let mut state = self.external_state();
        if only_idle_staked
            && !(named.is_some()
                && state.since_ms.is_none()
                && state.idle_since_ms.is_some()
                && state.session_id.as_deref() == named)
        {
            return false;
        }
        state.last_activity_ms = unix_ms();
        if let Some(named) = named {
            state.session_id = Some(named.to_string());
        }
        if state.since_ms.is_some() {
            return false;
        }
        if named.is_none() {
            state.session_id = None;
        }
        state.since_ms = Some(state.last_activity_ms);
        state.idle_since_ms = None;
        // A lead is here again: the hand-back clock stops.
        state.lead_away_since_ms = None;
        state.queue = std::mem::take(&mut state.undelivered);
        if let Some(dropped) = take_dropped_notice(&mut state) {
            state.queue.push_front(dropped);
        }
        state.memory_search_since_plan_create = false;
        state.bug_search_since_plan_create = false;
        drop(state);
        // A new lead reads the tier setup in its fresh tool list, so nothing
        // has changed since it last read it.
        self.tier_changes().mark_seen();
        if let Some(board) = self.board() {
            board.set_external_lead_attached(true);
        }
        true
    }

    /// Bring an idle-released lead back through its own hook. Only when the
    /// lead was released for silence (it has not really detached) and
    /// `session` names the Claude Code session that staked the claim: a hook
    /// from another session must never take the lead, and an anonymous lead
    /// has no hooks to come back with. Returns `true` when the lead attached
    /// again — which also clears the idle mark and keeps the claim staked,
    /// so it can come back the same way the next time it idles out.
    pub fn reattach_idle_external_lead(&self, session: Option<&str>) -> bool {
        self.attach_external_lead_locked(session, true)
    }

    /// Count a subagent's tool call of the staking session as the lead's
    /// presence: the lead sits in a foreground Agent call and is not idle.
    /// Only while the lead is attached and `session` names the session that
    /// staked it; it drains, attaches and re-attaches nothing. Returns
    /// whether it counted.
    pub fn note_external_presence(&self, session: Option<&str>) -> bool {
        let Some(session) = session.map(str::trim).filter(|session| !session.is_empty()) else {
            return false;
        };
        let mut state = self.external_state();
        if state.since_ms.is_none() || state.session_id.as_deref() != Some(session) {
            return false;
        }
        state.last_activity_ms = unix_ms();
        true
    }

    /// Remember a helper process that made a tool call while this external
    /// lead was attached. Does nothing while no external lead is attached.
    pub fn note_external_bridge(&self, bridge: &str) {
        let mut state = self.external_state();
        if state.since_ms.is_some() {
            state.bridges.insert(bridge.to_string());
        }
    }

    /// Forget a closing helper process and return how many leading helpers
    /// remain. The caller releases the lead only when this returns zero.
    pub fn forget_external_bridge(&self, bridge: &str) -> usize {
        let mut state = self.external_state();
        state.bridges.remove(bridge);
        state.bridges.len()
    }

    /// Hand the team back to the in-app lead and wake blocked waiters.
    /// Returns `true` when an external lead was attached.
    ///
    /// Notices it never read are not dropped: they move to the undelivered
    /// list, which [`TeamRuntime::take_undelivered_notices`] hands over (the
    /// caller gives them to the in-app lead, see
    /// `LeadRuntime::release_external_lead`).
    ///
    /// The staking session is kept: the idle release runs through here too,
    /// and that session's own hooks must still be able to re-attach it
    /// ([`TeamRuntime::reattach_idle_external_lead`]); a fresh claim or a
    /// forgotten idle lead clears it.
    pub fn detach_external_lead(&self) -> bool {
        self.detach_external_lead_at(None)
    }

    /// [`TeamRuntime::detach_external_lead`], or with `idle_at` the idle
    /// release: the lead is marked released for silence at that time under
    /// the same lock, so no notice can slip to the in-app lead between the
    /// detach and the mark.
    fn detach_external_lead_at(&self, idle_at: Option<u64>) -> bool {
        let was_attached = {
            let mut state = self.external_state();
            let was_attached = state.since_ms.take().is_some();
            // A real leave starts the hand-back clock (plan ee73bd2f decision
            // 1). An idle-released lead still counts as present until its
            // hold ends ([`TeamRuntime::end_idle_hold`]).
            if was_attached && idle_at.is_none() {
                state.lead_away_since_ms = Some(unix_ms());
            }
            state.idle_since_ms = idle_at.filter(|_| was_attached);
            state.bridges.clear();
            // They are newer than anything already held back.
            let unread = std::mem::take(&mut state.queue);
            state.undelivered.extend(unread);
            let records = self.records.try_lock().ok();
            trim_to_cap(&mut state, true, records.as_deref().map(Vec::as_slice));
            state.memory_search_since_plan_create = false;
            state.bug_search_since_plan_create = false;
            was_attached
        };
        if let Some(board) = self.board() {
            board.set_external_lead_attached(false);
        }
        self.external_wake.notify_waiters();
        was_attached
    }

    /// The external lead leaves (its session ended, it idled out, or the
    /// project closes): detach it as [`TeamRuntime::detach_external_lead`]
    /// does, which starts the hand-back clock. Nothing is handed back before
    /// the grace period (`[routing] agent_hand_back_minutes`) has passed: the
    /// agent watch keeps running for the agent workers and its passes run
    /// the hand-back check ([`TeamRuntime::hand_back_agent_workers`]). One
    /// check runs right away, so a grace of 0 hands back at once. Returns
    /// `true` when an external lead was attached.
    pub async fn leave_external_lead(&self) -> bool {
        self.leave_external_lead_at(None).await
    }

    /// Release an external lead that has been silent too long (the idle
    /// sweep), marking it idle at `at_ms`. It has not left: the notices it
    /// has not read, and every notice produced until it attaches again, are
    /// held for it ([`TeamRuntime::push_external_notice`]) instead of going
    /// to the in-app lead, and its next attach (its waiter, a tool call, or
    /// its own hook) hands them over in order. Until the hold ends it counts
    /// as present: no hand-back clock starts and no agent worker goes back
    /// ([`TeamRuntime::end_idle_hold`] ends it). Returns `true` when an
    /// external lead was attached.
    pub async fn idle_release_external_lead(&self, at_ms: u64) -> bool {
        self.leave_external_lead_at(Some(at_ms)).await
    }

    async fn leave_external_lead_at(&self, idle_at: Option<u64>) -> bool {
        let was_attached = self.detach_external_lead_at(idle_at);
        if was_attached && idle_at.is_none() {
            self.run_hand_back_after_leave().await;
        }
        was_attached
    }

    async fn run_hand_back_after_leave(&self) {
        self.ensure_agent_watch().await;
        if let Err(error) = self.hand_back_agent_workers().await {
            eprintln!("team: could not hand back agent workers after the lead left: {error}");
        }
    }

    /// Whether an idle hold has lasted the hand-back grace
    /// (`[routing] agent_hand_back_minutes`) as of `now_ms`: the lead has
    /// not come back, so the sweep turns the hold into a real release.
    pub fn idle_hold_expired(&self, now_ms: u64) -> bool {
        let idle_since = self.external_state().idle_since_ms;
        idle_since.is_some_and(|since| now_ms.saturating_sub(since) >= self.hand_back_grace_ms())
    }

    /// End an idle hold: the idle lead has really left (its hold expired, or
    /// its session closed). Its claim is forgotten, the hand-back clock
    /// counts from its idle release, and the hand-back check runs. The held
    /// notices stay on the undelivered list; the caller gives them to the
    /// in-app lead (`LeadRuntime::hand_held_notices_to_in_app_lead`).
    /// Returns `true` when a lead was idle.
    pub async fn end_idle_hold(&self) -> bool {
        let was_idle = {
            let mut state = self.external_state();
            let idle_since = state.idle_since_ms.take();
            // Only an idle lead's claim goes: a lead that re-attached since
            // the expiry check keeps its fresh stake.
            if idle_since.is_some() {
                state.session_id = None;
            }
            // The lead has been away since its idle release: at the hold's
            // ceiling the hand-back grace has already passed.
            if let Some(since) = idle_since.filter(|_| state.since_ms.is_none()) {
                state.lead_away_since_ms = Some(since);
            }
            idle_since.is_some()
        };
        if was_idle {
            self.run_hand_back_after_leave().await;
        }
        was_idle
    }

    /// The hand-back grace period in milliseconds, from `[routing]
    /// agent_hand_back_minutes`.
    fn hand_back_grace_ms(&self) -> u64 {
        let minutes = self
            .routing
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .agent_hand_back_minutes;
        minutes.saturating_mul(60_000)
    }

    /// Whether the external lead has been away for the grace period now.
    fn hand_back_grace_passed_now(&self) -> bool {
        let away_since = self.external_state().lead_away_since_ms;
        agent_watch::hand_back_grace_passed(away_since, unix_ms(), self.hand_back_grace_ms())
    }

    /// Move the hand-back clock back by `by_ms`, as if the lead had left
    /// that much earlier. Tests only.
    #[cfg(test)]
    pub(super) fn backdate_lead_away_for_test(&self, by_ms: u64) {
        let mut state = self.external_state();
        if let Some(since) = state.lead_away_since_ms.as_mut() {
            *since = since.saturating_sub(by_ms);
        }
    }

    /// Since when no external lead has been attached. Tests only.
    #[cfg(test)]
    pub(super) fn lead_away_since_for_test(&self) -> Option<u64> {
        self.external_state().lead_away_since_ms
    }

    /// Hand back every agent worker no Claude Code lead runs any more, once
    /// the lead has been away for the grace period (plan ee73bd2f decision
    /// 1): one that waits for its agent to be launched, or whose agent
    /// stalled. Before an unlaunched worker goes back, its agent is looked
    /// for under `~/.claude/projects` ([`agent_watch::find_launched_agent`]);
    /// one that is found is registered instead (decision 2). Each worker
    /// handed back becomes an ordinary interrupted Mnemo worker with the
    /// reason and what it was before (record, branch, checkout and commits
    /// kept), and the next lead gets one notice per worker. A running agent
    /// is left alone: its transcript may still be written. Does nothing while
    /// an external lead is attached or the grace has not passed. Returns the
    /// ids handed back.
    ///
    /// A worker on a host goes back only when it never got a session (plan
    /// 5e64ccd5): no session reported (`claude_session`), none found
    /// (`claude_agent_id`), and the host's latest `claude.watch` answered and
    /// found none. Its SSH session may otherwise still be writing, so a stalled
    /// remote worker is never handed back.
    pub(super) async fn hand_back_agent_workers(&self) -> Result<Vec<String>, String> {
        let _guard = self.merge_lock.lock().await;
        if self.external_lead_attached() || !self.hand_back_grace_passed_now() {
            return Ok(Vec::new());
        }
        let candidates: Vec<WorkerRecord> = self
            .records
            .lock()
            .await
            .iter()
            .filter(|worker| {
                worker.claude_agent.is_some()
                    && matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing)
            })
            .cloned()
            .collect();
        let mut due = Vec::new();
        for worker in candidates {
            let view = self.agent_view(&worker).await;
            if !agent_watch::hand_back_due(&worker, view.as_ref()) {
                continue;
            }
            if worker.remote.is_some() {
                if self.remote_never_started(&worker) {
                    due.push(worker);
                }
                continue;
            }
            if agent_watch::waits_for_agent(&worker)
                && self.register_launched_agent(&worker).await.is_some()
            {
                continue;
            }
            due.push(worker);
        }
        if due.is_empty() {
            return Ok(Vec::new());
        }
        let mut handed = Vec::new();
        let now = unix_ms();
        {
            let mut records = self.records.lock().await;
            for seen in &due {
                // Re-checked: the agent may have been registered meanwhile.
                let Some(worker) = records.iter_mut().find(|worker| worker.id == seen.id) else {
                    continue;
                };
                if worker.claude_agent.is_none()
                    || worker.claude_agent_id != seen.claude_agent_id
                    || worker.claude_session != seen.claude_session
                    || worker.status != seen.status
                {
                    continue;
                }
                agent_watch::hand_back(worker, now);
                handed.push(worker.clone());
            }
        }
        let mut notices = Vec::new();
        for worker in &handed {
            let dirty = self.worker_checkout_dirty(worker).await;
            notices.push(agent_watch::handed_back_notice(worker, dirty));
        }
        let handed: Vec<String> = handed.into_iter().map(|worker| worker.id).collect();
        for id in &handed {
            self.agent_watch.forget(id);
        }
        if handed.is_empty() {
            return Ok(handed);
        }
        // The records changed either way: a failed save is reported, and the
        // next save writes them.
        let saved = save_workers(
            &self.records,
            &self.usage,
            &self.save_lock,
            &self.persistence,
        )
        .await;
        let held: Vec<String> = notices
            .into_iter()
            .filter(|notice| !self.push_external_notice(notice.clone()))
            .collect();
        self.restore_undelivered_notices(held);
        let _ = self.signals.send(super::BoardSignal::Changed);
        saved.map(|()| handed)
    }

    /// Whether a remote agent worker never got a Claude Code session: none
    /// reported, none found, and its host's latest `claude.watch` answered
    /// without one.
    fn remote_never_started(&self, worker: &WorkerRecord) -> bool {
        agent_watch::waits_for_agent(worker)
            && worker.claude_session.is_none()
            && self
                .agent_watch
                .remote_seen(&worker.id)
                .is_some_and(|seen| !seen.failed && seen.session.is_none())
    }

    /// While a lead is attached, register the launched agent of every local
    /// agent worker that waits for its launch, as the hand-back does
    /// ([`Self::register_launched_agent`]), so the lead need not call
    /// `team_agent_started`; the lead gets one notice per agent registered.
    /// A worker whose agent is still unfound [`agent_watch::UNFOUND_AGENT_MS`]
    /// after its dispatch (or last reroute onto the agent tier) gets one
    /// notice asking for `team_agent_started`. The watcher runs this every
    /// few seconds; a pass that finds the merge lock taken is skipped.
    pub(super) async fn sweep_launched_agents(&self) {
        self.sweep_launched_agents_at(u128::from(unix_ms())).await;
    }

    /// [`Self::sweep_launched_agents`] at `now_ms` (tests move the clock).
    pub(super) async fn sweep_launched_agents_at(&self, now_ms: u128) {
        if !self.external_lead_attached() {
            return;
        }
        // Under the merge lock, as the hand-back and the WorktreeCreate claim
        // register: a claim never races a registration from here.
        let Ok(_guard) = self.merge_lock.try_lock() else {
            return;
        };
        let waiting: Vec<WorkerRecord> = self
            .records
            .lock()
            .await
            .iter()
            // An audit registers only through its gated claim (plan c0387e12).
            .filter(|worker| agent_watch::waits_for_local_agent(worker) && worker.kind != "audit")
            .cloned()
            .collect();
        for worker in waiting {
            let id = &worker.id;
            let (key, text) = if let Some(agent_id) = self.register_launched_agent(&worker).await {
                (
                    format!("agent-found:{id}:{agent_id}"),
                    format!(
                        "worker_id={id}
{id}: its Claude Code agent {agent_id} was found and registered; no team_agent_started needed."
                    ),
                )
            } else {
                let since = agent_watch::agent_since_ms(&worker);
                if now_ms.saturating_sub(since) < agent_watch::UNFOUND_AGENT_MS
                    || !self.agent_watch.note_unfound(id, since)
                {
                    continue;
                }
                (
                    format!("agent-unfound:{id}:{since}"),
                    format!(
                        "worker_id={id}
{id}'s Claude Code agent was not found 3 minutes after its dispatch. If you launched it, call team_agent_started with worker_id={id} and the agent's id; if not, launch the Agent with its claude_agent block."
                    ),
                )
            };
            let _ = self.signals.send(super::BoardSignal::Notice { key, text });
        }
    }

    /// Look for the agent the lead launched for an agent worker that awaits
    /// its launch and register it as `team_agent_started` would: before the
    /// worker is handed back (plan ee73bd2f decision 2), and on the launch
    /// sweep while a lead is attached ([`Self::sweep_launched_agents`]).
    /// Returns the agent registered. The caller holds the merge lock.
    async fn register_launched_agent(&self, worker: &WorkerRecord) -> Option<String> {
        // An audit's agent registers only through the gated WorktreeCreate
        // claim (plan c0387e12): a transcript that names its branch proves
        // nothing about which agent type ran.
        if worker.kind == "audit" {
            return None;
        }
        // Newer than the dispatch, or than the last reroute onto the agent
        // tier when the worker moved there later.
        let since_ms = agent_watch::agent_since_ms(worker);
        let taken: Vec<String> = self
            .records
            .lock()
            .await
            .iter()
            .filter(|other| other.id != worker.id)
            .filter_map(|other| other.claude_agent_id.clone())
            .collect();
        let launched =
            agent_watch::find_launched_agent(&self.agent_watch, worker, since_ms, &taken)?;
        if launched.matches > 1 {
            eprintln!(
                "team: {} launched agent transcripts name {}; registering the newest, agent {}",
                launched.matches, worker.id, launched.agent_id
            );
        }
        let path = launched.path.to_string_lossy().into_owned();
        match self
            .agent_started(&worker.id, &launched.agent_id, Some(&path))
            .await
        {
            Ok(_) => {
                eprintln!(
                    "team: found the launched agent {} of {} under ~/.claude/projects and registered it",
                    launched.agent_id, worker.id
                );
                Some(launched.agent_id)
            }
            Err(error) => {
                eprintln!(
                    "team: could not register the launched agent {} of {}: {error}",
                    launched.agent_id, worker.id
                );
                None
            }
        }
    }

    /// Whether an external lead currently leads this team.
    pub fn external_lead_attached(&self) -> bool {
        self.external_state().since_ms.is_some()
    }

    /// Which recall an external-lead `plan_create` still owes: `None` when
    /// nothing is missing or when no external lead is attached. A `bug_fixing`
    /// plan additionally requires a search narrowed to bug records.
    pub fn external_plan_create_missing_recall(
        &self,
        bug_fixing: bool,
    ) -> Option<MissingRecall> {
        let state = self.external_state();
        state.since_ms?;
        if !state.memory_search_since_plan_create {
            return Some(MissingRecall::MemorySearch);
        }
        if bug_fixing && !state.bug_search_since_plan_create {
            return Some(MissingRecall::BugSearch);
        }
        None
    }

    /// Refuse an external-lead plan until its attachment searched memory.
    /// Bug-fixing plans additionally require a search narrowed to bug records.
    pub fn external_plan_create_refusal(&self, bug_fixing: bool) -> Option<String> {
        self.external_plan_create_missing_recall(bug_fixing)
            .map(MissingRecall::refusal)
    }

    /// Record a successful external-lead memory search for the current
    /// attachment and current plan-creation window.
    pub fn record_external_memory_search(&self, bug_search: bool) {
        let mut state = self.external_state();
        if state.since_ms.is_some() {
            state.memory_search_since_plan_create = true;
            state.bug_search_since_plan_create |= bug_search;
        }
    }

    /// Start a fresh required-search window after a successful plan_create.
    pub fn record_external_plan_create(&self) {
        let mut state = self.external_state();
        if state.since_ms.is_some() {
            state.memory_search_since_plan_create = false;
            state.bug_search_since_plan_create = false;
        }
    }

    /// When the external lead attached (Unix epoch milliseconds), if it is.
    pub fn external_lead_since_ms(&self) -> Option<u64> {
        self.external_state().since_ms
    }

    /// Remember that the external lead was released for silence at `at_ms`
    /// rather than leaving. No-op while it is attached. Tests only: the idle
    /// sweep marks it through [`TeamRuntime::idle_release_external_lead`].
    #[cfg(test)]
    pub(crate) fn mark_external_lead_idle(&self, at_ms: u64) {
        let mut state = self.external_state();
        if state.since_ms.is_none() {
            state.idle_since_ms = Some(at_ms);
        }
    }

    /// When the external lead was released for silence, if it has not
    /// attached again or detached since.
    pub fn external_lead_idle_since_ms(&self) -> Option<u64> {
        self.external_state().idle_since_ms
    }

    /// The lead state a `team_status` answer reports, read under one lock so
    /// an attach or idle release cannot land between the two timestamps.
    pub(super) fn lead_status(&self) -> TeamLeadStatus {
        let (since_ms, idle_since_ms) = {
            let state = self.external_state();
            (state.since_ms, state.idle_since_ms)
        };
        TeamLeadStatus {
            kind: if since_ms.is_some() || idle_since_ms.is_some() {
                "external"
            } else {
                "in_app"
            },
            attached: since_ms.is_some(),
            since_ms,
            idle_since_ms,
        }
    }

    /// Record a call from the external lead (keeps it from idling out).
    pub fn touch_external_lead(&self) {
        self.external_state().last_activity_ms = unix_ms();
    }

    /// Whether the attached external lead has been silent for `idle_ms` as of
    /// `now_ms`. A blocked waiter counts as presence, so a long-poll never
    /// idles out.
    pub fn external_idle_expired(&self, now_ms: u64, idle_ms: u64) -> bool {
        let state = self.external_state();
        state.since_ms.is_some()
            && state.waiters == 0
            && now_ms.saturating_sub(state.last_activity_ms) >= idle_ms
    }

    /// Whether a `wait` long-poll is blocked right now.
    pub fn external_waiter_alive(&self) -> bool {
        self.external_state().waiters > 0
    }

    /// Queue a notice for the external lead and wake any waiter. The text is
    /// the exact string the in-app lead would have been sent.
    ///
    /// The check and the push happen under one lock: with no external lead
    /// attached nothing is queued and this returns `false`, so the caller
    /// gives the notice to the in-app lead instead (a detach can never
    /// strand a notice in a queue nobody reads).
    ///
    /// A lead released for silence has not left: its notices are held for
    /// it, after the ones it never read, and this returns `true`. Its next
    /// attach hands them over in order; a real detach forgets the idle lead
    /// and gives them to the in-app lead (`LeadRuntime::release_external_lead`).
    pub fn push_external_notice(&self, text: String) -> bool {
        self.push_external_notice_inner(text, true)
    }

    fn push_external_notice_inner(&self, text: String, hold_for_idle: bool) -> bool {
        {
            let mut state = self.external_state();
            let announces = announce_key(&text);
            if state.since_ms.is_none() {
                if !hold_for_idle || state.idle_since_ms.is_none() {
                    return false;
                }
                state.record_announced(announces);
                state.undelivered.push_back(text);
                let records = self.records.try_lock().ok();
                trim_to_cap(&mut state, true, records.as_deref().map(Vec::as_slice));
                return true;
            }
            state.record_announced(announces);
            state.queue.push_back(text);
            let records = self.records.try_lock().ok();
            trim_to_cap(&mut state, false, records.as_deref().map(Vec::as_slice));
        }
        self.external_wake.notify_waiters();
        true
    }

    /// Take every queued notice, oldest first.
    /// [`TeamRuntime::push_external_notice`] for a request that needs a lead
    /// now: an idle-released lead counts as absent, so this returns `false`
    /// and the caller gives it to the in-app lead (the user's "Plan this").
    pub fn push_attached_external_notice(&self, text: String) -> bool {
        self.push_external_notice_inner(text, false)
    }

    /// A notice saying how many older ones were dropped over the cap leads.
    pub fn drain_external_notices(&self) -> Vec<String> {
        let mut state = self.external_state();
        let mut taken: Vec<String> = take_dropped_notice(&mut state).into_iter().collect();
        taken.extend(state.queue.drain(..));
        taken
    }

    /// Drop the queued notices whose worker has moved on (a stale tagged
    /// notice), so they neither count against a hook's budget nor as held.
    pub(crate) async fn prune_stale_external_notices(&self) {
        let records = self.records.lock().await;
        self.external_state()
            .queue
            .retain(|notice| notice_is_current(notice, &records));
    }

    /// Take queued notices, oldest first, while their text (with a `- `
    /// bullet and a line break each) fits in `max_chars`; stop at the first
    /// one that does not, so the order holds. Returns the taken notices and
    /// how many stay queued. A hook's context is shown cut off past a size,
    /// so a notice too long for it waits for a waiter or a tool result.
    pub fn drain_external_notices_within(&self, max_chars: usize) -> (Vec<String>, usize) {
        let mut state = self.external_state();
        let mut used = 0usize;
        let mut taken: Vec<String> = take_dropped_notice(&mut state).into_iter().collect();
        while let Some(front) = state.queue.front() {
            let cost = front.chars().count() + 3;
            if used + cost > max_chars {
                break;
            }
            used += cost;
            if let Some(notice) = state.queue.pop_front() {
                taken.push(notice);
            }
        }
        (taken, state.queue.len())
    }

    /// Keep the notices that still describe their worker: a tagged notice
    /// whose worker moved on, or no longer exists, is dropped. Untagged
    /// notices always stay.
    pub(crate) async fn current_notices(&self, notices: Vec<String>) -> Vec<String> {
        let records = self.records.lock().await;
        notices
            .into_iter()
            .filter(|notice| notice_is_current(notice, &records))
            .collect()
    }

    /// Put notices that were drained but never reached the external lead
    /// (the response write failed) back at the front of its queue, in their
    /// original order. If the lead detached meanwhile they join the
    /// undelivered list instead, ahead of anything newer.
    pub fn requeue_external_notices(&self, notices: Vec<String>) {
        if notices.is_empty() {
            return;
        }
        {
            let mut state = self.external_state();
            let attached = state.since_ms.is_some();
            let target = if attached {
                &mut state.queue
            } else {
                &mut state.undelivered
            };
            for notice in notices.into_iter().rev() {
                target.push_front(notice);
            }
            let records = self.records.try_lock().ok();
            trim_to_cap(&mut state, !attached, records.as_deref().map(Vec::as_slice));
        }
        self.external_wake.notify_waiters();
    }

    /// The notices held for a lead that is not attached, left in place.
    /// Tests only.
    #[cfg(test)]
    pub(crate) fn held_notices_for_test(&self) -> Vec<String> {
        self.external_state().undelivered.iter().cloned().collect()
    }

    /// Take the notices an external lead never read and the in-app lead has
    /// not yet received, oldest first.
    /// A notice saying how many older ones were dropped over the cap leads.
    pub fn take_undelivered_notices(&self) -> Vec<String> {
        let mut state = self.external_state();
        let mut taken: Vec<String> = take_dropped_notice(&mut state).into_iter().collect();
        taken.extend(state.undelivered.drain(..));
        taken
    }

    /// Put notices the in-app lead could not take back on the undelivered
    /// list, ahead of anything newer.
    pub fn restore_undelivered_notices(&self, notices: Vec<String>) {
        let mut state = self.external_state();
        for notice in notices.into_iter().rev() {
            state.undelivered.push_front(notice);
        }
        let records = self.records.try_lock().ok();
        trim_to_cap(&mut state, true, records.as_deref().map(Vec::as_slice));
    }

    /// Finish a Claude Code agent worker (`team_agent_done`): record its
    /// final report, mark it completed or failed, and bump the turn as the
    /// pump's Finished handling does. Only a worker that runs as a Claude
    /// Code agent, in status Working, Fixing or Interrupted, can be closed this
    /// way; anything else is refused with the reason. The finished (or
    /// failed) notice then reaches the lead through
    /// [`TeamRuntime::push_agent_done_notice`].
    pub async fn agent_done(
        &self,
        worker_id: &str,
        report: String,
        failed: bool,
    ) -> Result<WorkerRecord, String> {
        self.agent_done_with_snapshot(worker_id, report, failed, None)
            .await
    }

    /// `agent_done` with an optional saved-worker override for the
    /// persistence regression seam.
    ///
    /// On a run Mnemo already finished itself (the agent's transcript said
    /// it ended, [`TeamRuntime::auto_finish_agent`]) the call succeeds
    /// without a second finished notice: a non-empty report replaces the
    /// agent's last message, and `failed` marks the worker Failed and sends
    /// the failed notice.
    pub(super) async fn agent_done_with_snapshot(
        &self,
        worker_id: &str,
        report: String,
        failed: bool,
        snapshot_override: Option<WorkerRecord>,
    ) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        let record = self.worker(worker_id).await?;
        if record.claude_agent.is_none() {
            return Err(format!(
                "{worker_id} does not run as a Claude Code agent: team_agent_done only finishes agent workers"
            ));
        }
        if self.agent_watch.auto_finished(&record) {
            let worker = self
                .close_agent_run_locked(&record, report, failed, true, None, snapshot_override)
                .await?;
            if failed {
                self.agent_watch.clear_auto_finished(worker_id);
                self.push_agent_done_notice(&worker, true, false, &[]);
            }
            return Ok(worker);
        }
        // Called once per agent run: the first run, a continuation after
        // team_message, or a fix round after team_route_fix.
        if !matches!(
            record.status,
            WorkerStatus::Working | WorkerStatus::Interrupted | WorkerStatus::Fixing
        ) {
            let status = serde_json::to_value(record.status)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_else(|| "not working".to_string());
            return Err(format!(
                "{worker_id} is {status}: team_agent_done needs a Working, Fixing or Interrupted agent worker"
            ));
        }
        // A read-only audit agent that changed its checkout fails instead of
        // finishing (plan c0387e12).
        let violation = self.audit_checkout_violation(&record).await;
        let (report, failed) = match violation.as_deref() {
            Some(violation) => (failed_audit_report(violation, &report), true),
            None => (report, failed),
        };
        self.fold_stray_agent_worktree(&record).await;
        let worker = self
            .close_agent_run_locked(&record, report, failed, false, violation, snapshot_override)
            .await?;
        let dirty = if failed { Vec::new() } else { super::pump::finished_dirty_paths(&*self.git, &worker).await };
        self.push_agent_done_notice(&worker, failed, false, &dirty);
        Ok(worker)
    }

    /// Finish the worker of an agent run whose transcript says it ended, as
    /// `team_agent_done` with `failed=false` would: the agent's last message
    /// (or [`NO_FINAL_MESSAGE`]) is the report, the worker is Completed, a
    /// fix round closes, and the lead gets the ordinary finished notice with
    /// the report. Only while the worker still runs that same run (same
    /// agent, same turn, Working or Fixing), re-checked under the merge lock,
    /// so a lead's `team_agent_done` that got there first is not doubled.
    /// Returns whether it finished the worker.
    pub(super) async fn auto_finish_agent(&self, run: &FinishedRun) -> Result<bool, String> {
        // Read before the lock: the transcript can be long. A remote
        // worker's host already read it.
        let report = run
            .report
            .clone()
            .or_else(|| {
                run.transcript
                    .as_deref()
                    .and_then(|path| agent_log::last_assistant_text_of(std::path::Path::new(path)))
            })
            .unwrap_or_else(|| NO_FINAL_MESSAGE.to_string());
        let _guard = self.merge_lock.lock().await;
        let Ok(record) = self.worker(&run.worker_id).await else {
            return Ok(false);
        };
        let same_run = record.claude_agent.is_some()
            && record.claude_agent_id.as_deref() == Some(run.agent_id.as_str())
            && record.turns == run.turns
            && matches!(record.status, WorkerStatus::Working | WorkerStatus::Fixing);
        if !same_run {
            return Ok(false);
        }
        // A read-only audit agent that changed its checkout fails instead of
        // finishing (plan c0387e12).
        let violation = self.audit_checkout_violation(&record).await;
        let (report, failed) = match violation.as_deref() {
            Some(violation) => (failed_audit_report(violation, &report), true),
            None => (report, false),
        };
        self.fold_stray_agent_worktree(&record).await;
        let worker = self
            .close_agent_run_locked(&record, report, failed, false, violation, None)
            .await?;
        // Marked before the merge lock is released, so a team_agent_done
        // waiting on it finds the run finished.
        self.agent_watch.mark_auto_finished(&worker);
        // A worker on a host: its shadow copy catches up with the node tip
        // before the lead reads the notice and checks it. Best-effort.
        if worker.remote.is_some() {
            if let Err(error) = self.sync_remote(&worker.id).await {
                eprintln!(
                    "team: could not sync {} from its host after its session ended: {error}",
                    worker.id
                );
            }
        }
        let dirty = if failed { Vec::new() } else { super::pump::finished_dirty_paths(&*self.git, &worker).await };
        self.push_agent_done_notice(&worker, failed, true, &dirty);
        Ok(true)
    }

    /// When the finishing agent ran in a worktree of Claude Code's own instead
    /// of its worker's pool (bug 471525a2), fold its commits onto the
    /// worker's branch as a clean fast-forward and remove that worktree, or
    /// leave everything as it is; either way the lead gets a notice saying
    /// which. An agent that started in another folder, typically the lead
    /// checkout (bug 428191c9), gets a notice only when it made no commits and
    /// that folder is dirty. The caller holds the merge lock. An audit never
    /// commits, so it is skipped.
    async fn fold_stray_agent_worktree(&self, record: &WorkerRecord) {
        if record.kind == "audit" {
            return;
        }
        let Some(folded) = super::fallback_worktree::fold_stray_worktree(&*self.git, record).await else {
            return;
        };
        let _ = self.signals.send(super::BoardSignal::Notice {
            key: format!(
                "fallback-worktree:{}:{}:{}",
                record.id,
                record.claude_agent_id.as_deref().unwrap_or_default(),
                record.turns
            ),
            text: format!("worker_id={}\n{}", record.id, folded.text()),
        });
    }

    /// Close one agent run on `previous` (the record the caller checked
    /// under the merge lock it holds) and save it. A run closes Completed or
    /// Failed with `report`, a counted turn, and its fix round closed. With
    /// `after_auto` the run was already closed by Mnemo: only a non-empty
    /// `report` replaces the stored one and `failed` marks it Failed. A
    /// failed save restores what this changed and returns the error.
    ///
    /// An audit's run records `violation` (a failed unchanged-checkout check)
    /// for good; an audit that completes has delivered its report. After a
    /// recorded violation a later report never replaces the failure's.
    async fn close_agent_run_locked(
        &self,
        previous: &WorkerRecord,
        report: String,
        failed: bool,
        after_auto: bool,
        violation: Option<String>,
        snapshot_override: Option<WorkerRecord>,
    ) -> Result<WorkerRecord, String> {
        let worker_id = previous.id.as_str();
        self.disarm_audit_launch(worker_id);
        // Where the closed run ends in the agent's transcript: an assistant
        // record past it means the lead continued the agent (plan e9cc916d).
        let closed_at = if after_auto {
            None
        } else {
            self.agent_watch.close_point(previous)
        };
        // Serialize the whole mutation/write/rollback section. Other savers
        // take this guard before cloning records, so none can observe or
        // persist the transient Completed state.
        let save_guard = self.save_lock.lock().await;
        self.update_worker(worker_id, |worker| {
            if after_auto {
                if failed {
                    worker.status = WorkerStatus::Failed;
                    worker.report_delivered = false;
                }
                if !report.trim().is_empty() && worker.audit_violation.is_none() {
                    worker.report = Some(report);
                }
                return;
            }
            worker.status = if failed {
                WorkerStatus::Failed
            } else {
                WorkerStatus::Completed
            };
            if worker.kind == "audit" {
                worker.report_delivered = !failed;
                if violation.is_some() {
                    worker.audit_violation = violation;
                }
            }
            worker.turns = worker.turns.saturating_add(1);
            worker.pending = None;
            worker.compacting = false;
            worker.report = Some(report);
            worker.claude_agent_closed_at = closed_at;
            // A finished fix round closes, as a Mnemo worker's does when its
            // fix turn ends.
            worker.fixer_finding_id = None;
        })
        .await;
        if let Err(error) = save_workers_now_locked(
            &self.records,
            &self.usage,
            &self.persistence,
            snapshot_override,
            &save_guard,
        )
        .await
        {
            // No notice has been queued yet. Restore only the fields this
            // completion changed; a concurrent routing classification or
            // other independent update must survive the rollback.
            let mut records = self.records.lock().await;
            if let Some(worker) = records.iter_mut().find(|worker| worker.id == worker_id) {
                worker.status = previous.status;
                worker.turns = previous.turns;
                worker.pending = previous.pending.clone();
                worker.compacting = previous.compacting;
                worker.report = previous.report.clone();
                worker.fixer_finding_id = previous.fixer_finding_id.clone();
                worker.report_delivered = previous.report_delivered;
                worker.audit_violation = previous.audit_violation.clone();
                worker.claude_agent_closed_at = previous.claude_agent_closed_at;
            }
            return Err(error);
        }
        drop(save_guard);
        self.worker(worker_id).await
    }

    /// Deliver the finished (or failed) notice for a Claude Code agent
    /// worker `team_agent_done` closed: the pump's exact notice shape, so
    /// the review skill applies to it unchanged. The tag is built from the
    /// completed record — an agent worker's generation is 0 (it never had
    /// a session) and its turn was just bumped, so `current_notices` keeps
    /// the notice. It rides the external-lead queue when one is attached
    /// (the tool answer drains it); otherwise it parks on the undelivered
    /// list for whoever leads next.
    /// `with_report` quotes the stored report after the finished line: the
    /// lead did not write it (Mnemo finished the run from the agent's
    /// transcript).
    fn push_agent_done_notice(
        &self,
        worker: &WorkerRecord,
        failed: bool,
        with_report: bool,
        dirty: &[String],
    ) {
        let step = match (&worker.plan_id, worker.plan_step) {
            (Some(plan), Some(step)) => format!(" on plan {plan} step {}", step + 1),
            _ => String::new(),
        };
        let audit = worker.kind == "audit";
        let detail = if audit {
            audit_agent_done_detail(worker, failed)
        } else if failed {
            // A failed agent worker is never reviewed: name the failure,
            // quote the agent's report, and offer the ways forward.
            let report = worker
                .report
                .as_deref()
                .map(|report| format!("\n\nIts report: {report}"))
                .unwrap_or_default();
            format!(
                "{} could not finish its turn{step}: the Claude Code agent failed.{report}\nTo try again, dispatch the step again (a fresh worker id), or team_stop this worker to clear it.",
                worker.name
            )
        } else if with_report && agent_watch::waits_on_lead(worker) {
            // A read-back agent's question turn (plan e9cc916d decision 8):
            // the lead answers it, there is nothing to review yet.
            let report = worker.report.as_deref().unwrap_or(NO_FINAL_MESSAGE);
            let id = &worker.id;
            format!(
                "{} finished its read-back turn{step}. {id} asked its read-back questions (below). Answer them: team_message {id}, then SendMessage to its agent.\nIts Claude Code agent's last message:\n{}",
                worker.name,
                agent_watch::clip_report(report)
            )
        } else if with_report {
            let report = worker.report.as_deref().unwrap_or(NO_FINAL_MESSAGE);
            format!(
                "{}\nIts Claude Code agent ended; its last message is the report:\n{}",
                finished_notice(worker, dirty),
                agent_watch::clip_report(report)
            )
        } else {
            finished_notice(worker, dirty)
        };
        let tag = TurnTag::of(
            worker,
            worker.generation,
            if failed {
                NoticeState::Failed
            } else {
                NoticeState::Finished
            },
        )
        .suffix();
        let text = {
            use std::fmt::Write as _;
            let mut text = String::new();
            let _ = writeln!(text, "{TEAM_NOTICE_PREFIX} worker_id={}{}", worker.id, tag);
            let _ = writeln!(text, "{detail}");
            let advice = if audit {
                "Use team_status with this exact worker_id. Never infer lifecycle from Git, files, timestamps, or team.json."
            } else {
                "Use team_status with this exact worker_id. Fix findings through your own agent (SendMessage to it); team_stop clears the worker. Never infer lifecycle from Git, files, timestamps, or team.json."
            };
            let _ = write!(text, "{advice}");
            text
        };
        if !self.push_external_notice(text.clone()) {
            self.restore_undelivered_notices(vec![text]);
        }
    }

    /// What the waiter's five-minute check reads (read-only): every worker's
    /// state (id, status, turn, review tip, merge commit, each check's name,
    /// result and tip, the last check run Mnemo finished and recorded) and
    /// what the notices pushed so far announced.
    pub async fn reconcile_view(&self) -> serde_json::Value {
        let workers: Vec<serde_json::Value> = self
            .records
            .lock()
            .await
            .iter()
            .map(|worker| {
                serde_json::json!({
                    "id": worker.id,
                    "status": worker.status,
                    "turn": format!("{}.{}", worker.generation, worker.turns),
                    "review_tip": worker.review.as_ref().map(|review| review.tip.clone()),
                    "merge": worker.merge.as_ref().map(|merge| merge.commit.clone()),
                    "checks": worker
                        .checks
                        .iter()
                        .map(|check| serde_json::json!({
                            "name": check.name,
                            "status": check.status,
                            "tip": check.tip,
                        }))
                        .collect::<Vec<_>>(),
                    "check_run": self.check_runs.last_recorded(&worker.id),
                })
            })
            .collect();
        let state = self.external_state();
        let announced: Vec<serde_json::Value> = state
            .announced
            .iter()
            .map(|(seq, key)| serde_json::json!({ "seq": seq, "key": key }))
            .collect();
        serde_json::json!({ "workers": workers, "announced": announced, "seq": state.announce_seq })
    }

    /// Record `keys` as announced: the waiter's five-minute check calls this
    /// when it shows the lead a change a notice never carried, so no waiter
    /// shows it twice.
    pub fn acknowledge_announced(&self, keys: Vec<String>) {
        let mut state = self.external_state();
        for key in keys {
            state.record_announced(Some(key));
        }
    }

    /// The queued notices, left in place.
    pub fn peek_external_notices(&self) -> Vec<String> {
        self.external_state().queue.iter().cloned().collect()
    }

    /// Block until a notice is queued (then drain and return all of them), the
    /// external lead detaches, or `timeout` passes (then return `[]`).
    pub async fn wait_external_notices(&self, timeout: std::time::Duration) -> Vec<String> {
        self.wait_external(timeout).await.notices
    }

    /// Like [`TeamRuntime::wait_external_notices`], and says how the wait
    /// ended.
    pub async fn wait_external(&self, timeout: std::time::Duration) -> ExternalWait {
        let _waiter = ExternalWaiter::new(self);
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // Arm the wake-up before looking, so a push in between is not lost.
            let woken = self.external_wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            let notices = self.current_notices(self.drain_external_notices()).await;
            if !notices.is_empty() {
                return ExternalWait {
                    notices,
                    status: ExternalWaitStatus::Notices,
                };
            }
            if !self.external_lead_attached() {
                return ExternalWait {
                    notices,
                    status: ExternalWaitStatus::Detached,
                };
            }
            if tokio::time::timeout_at(deadline, woken).await.is_err() {
                let notices = self.current_notices(self.drain_external_notices()).await;
                let status = if !notices.is_empty() {
                    ExternalWaitStatus::Notices
                } else if self.external_lead_attached() {
                    ExternalWaitStatus::Timeout
                } else {
                    ExternalWaitStatus::Detached
                };
                return ExternalWait { notices, status };
            }
        }
    }

    /// A short board, workers and tiers line for the external lead's session
    /// start.
    pub async fn external_summary(&self) -> String {
        let (running, waiting, merged, total) = {
            let workers = self.records.lock().await;
            (
                ledger::live_turns(&workers),
                workers
                    .iter()
                    .filter(|w| {
                        !audit_finished(w)
                            && matches!(
                                w.status,
                                WorkerStatus::Completed
                                    | WorkerStatus::InReview
                                    | WorkerStatus::NeedsYou
                                    | WorkerStatus::Failed
                                    | WorkerStatus::Conflict
                                    | WorkerStatus::Interrupted
                            )
                    })
                    .count(),
                workers.iter().filter(|w| ledger::merged(w)).count(),
                workers.len(),
            )
        };
        let mut summary = format!(
            "Mnemo2 team: {running} worker(s) running, {waiting} waiting on you (review, blocked or failed), {merged} merged, {total} total."
        );
        let plans: Vec<String> = self
            .board()
            .and_then(|board| board.list().ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|plan| plan.status == BoardStatus::Open)
            .map(|plan| {
                let done = plan.steps.iter().filter(|step| step.done).count();
                format!("{} \"{}\" ({done}/{} steps done)", plan.id, plan.title, plan.steps.len())
            })
            .collect();
        if plans.is_empty() {
            summary.push_str(" No open plans.");
        } else {
            summary.push_str(&format!(" Open plans: {}.", plans.join("; ")));
        }
        if let Some(tiers) = self.tier_guidance() {
            summary.push_str(&format!(" Tiers - {}", tiers.replace('\n', "; ")));
        }
        summary
    }
}

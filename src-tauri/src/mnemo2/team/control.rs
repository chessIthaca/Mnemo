// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Worker control: messages and steers, drift checks, pause, stop,
//! resume, model changes and compaction - everything that drives a live
//! worker session from the outside.

use mnemo::project::git_seam::{Git, Untracked};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use mnemo::route_question;
use mnemo::app::worktrees::{current_branch, ensure_pool_checkout_registered};
use mnemo::headless::{SessionCommand, Transcript};
use mnemo::headless::session::ModelSwitch;
use tokio::sync::Mutex;

use crate::mnemo2::phase3;
use crate::mnemo2::dispatch_routing::{
    DispatchRoutingRow, RoutingMode, TEXT_MAX_CHARS, classify_dispatch,
};

use serde_json::{Value, json};

use super::agent_watch;
use super::deletion::{CheckoutKind, validated_checkout, worker_checkout};
use super::dispatch::{claude_agent_block, claude_session_block};
use super::{
    LiveWorker, RECOVERED_WORKTREE_CLEANUP_ERROR, TeamRuntime, WorkerSessionSpec,
    cleanup_agent_worktree, merge_conflicts_only, merge_record_from_git, now_key, status_name,
    unix_ms,
};
use super::nudge::{
    NUDGE_STRIKE_LIMIT, claim_nudge, deliver_nudge, drift_text, message_can_show_drift,
    nudge_ignored_row,
};
use super::pump::{pump_worker, snapshot_model};
use super::record::{
    ChangeSource, InboxEntry, InboxKind, MessageSender, WorkerRecord, WorkerStatus, append_inbox,
    agent_continue_prompt, agent_resume_refusal, agent_worker_refusal, audit_finished, audit_finished_error,
    agent_prompt, fresh_launch_token, kickoff_message, note_model, remote_agent_prompt,
    session_model_spec, with_launch_token,
};
use super::routing::{
    NUDGE_LADDER, final_tier, logs_label, logs_routing, next_tier_above, outcome_row,
    reroute_destination, tier_is_above,
};

/// The refusal of a resume while Mnemo2 shuts the team down.
const CLOSING_RESUME_ERROR: &str = "Mnemo2 is closing; the worker cannot be resumed now";

/// What the lead chose for a resume onto a tier: the tier or model, the
/// effort, whether a handed-back worker's dirty checkout may be taken over, and
/// where the worker continues (`"local"` or nothing).
pub(super) struct ResumeChoice<'a> {
    pub(super) tier: Option<&'a str>,
    pub(super) model: Option<String>,
    pub(super) reasoning_effort: Option<String>,
    pub(super) keep_changes: bool,
    pub(super) host: Option<&'a str>,
}

/// What a resume onto a tier did: the worker, and the `claude_agent` block
/// when the move handed its step to the external lead's Claude Code agent
/// (plan e52e0be1 decision 5) instead of switching its model — or, for a
/// worker on a host, the `claude_session` block the lead starts its session
/// over SSH with (plan 5e64ccd5).
pub(super) struct TierResume {
    pub(super) worker: WorkerRecord,
    pub(super) claude_agent: Option<Value>,
    pub(super) claude_session: Option<Value>,
}

impl TierResume {
    fn switched(worker: WorkerRecord) -> Self {
        Self {
            worker,
            claude_agent: None,
            claude_session: None,
        }
    }
}

/// The answer in place of a `claude_session` block for a worker whose host is
/// no longer linked to an SSH connection: unlinking withdrew the user's
/// approval to start Claude workers there (plan 5e64ccd5 decision D1).
pub(super) fn unlinked_session_text(node: &str) -> String {
    format!(
        "host '{node}' is no longer linked to an SSH connection; team_resume with host \"local\" moves the worker here, or link the host again"
    )
}

/// The refusal of a Claude Code hand-off for a worker on a host whose SSH
/// connection is not linked (plan 5e64ccd5): Mnemo cannot name where the lead
/// starts its session.
fn no_ssh_link_error(node: &str) -> String {
    format!(
        "host '{node}' has no SSH connection linked; team_resume with host \"local\" first or link the host with team_hosts"
    )
}

impl TeamRuntime {
    /// Send a message to a worker with its sender attached. A busy worker gets
    /// it as a steer; an idle worker starts a new turn with it.
    pub async fn message(
        &self,
        worker_id: &str,
        text: String,
        sender: MessageSender,
    ) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        self.proving_guard(worker_id)?;
        let record = self.worker(worker_id).await?;
        // A Claude Code agent worker has no session to message: the external
        // lead continues its agent with SendMessage, so the message is only
        // recorded here (plan ca7f2177 decision 5). Anyone else is refused.
        if record.claude_agent.is_some() && sender == MessageSender::ExternalLead {
            return self.message_agent_locked(&record, text, sender).await;
        }
        if let Some(refusal) = agent_worker_refusal(&record) {
            return Err(refusal);
        }
        self.message_inner(worker_id, text, sender).await
    }

    /// `team_message` on a worker that runs as a Claude Code agent: record
    /// the inbox entry as for a Mnemo worker and move an idle worker back to
    /// work (Fixing while a fix round is open), without any session. The
    /// lead's answer carries the SendMessage instruction. A worker that has
    /// ended or merged keeps its refusal. The caller holds the merge lock.
    async fn message_agent_locked(
        &self,
        record: &WorkerRecord,
        text: String,
        sender: MessageSender,
    ) -> Result<WorkerRecord, String> {
        if text.trim().is_empty() {
            return Err("the worker message is empty".to_string());
        }
        let idle = match record.status {
            WorkerStatus::Working | WorkerStatus::Fixing => false,
            WorkerStatus::Interrupted
            | WorkerStatus::Completed
            | WorkerStatus::InReview
            | WorkerStatus::Conflict => true,
            _ => return Err(agent_worker_refusal(record).unwrap_or_default()),
        };
        let mut run_floor = None;
        if idle {
            // A new run, recorded before the worker is back at work: no
            // watcher pass may see it working without the new run's floor
            // and take the previous run's finish for this one. The floor is
            // kept on the record, so it also survives a Mnemo restart.
            // A run Mnemo closed starts its successor at the close point, so a
            // turn the agent already wrote after the close (the lead's
            // SendMessage came first) counts for the new run (plan e9cc916d).
            run_floor = match record.claude_agent_closed_at {
                Some(at) => self.agent_watch.note_run_start_at(record, now_key(), at),
                None => self.agent_watch.note_run_start(record, now_key()),
            };
        }
        self.update_worker(&record.id, |worker| {
            append_inbox(
                worker,
                InboxEntry {
                    sender,
                    kind: InboxKind::Prompt,
                    text: text.clone(),
                    at_ms: now_key(),
                },
            );
            if idle {
                super::record::agent_back_to_work(worker, run_floor);
            }
        })
        .await;
        #[cfg(test)]
        self.probe_run_start().await;
        self.persist().await?;
        // A registered agent back at work is watched again.
        self.ensure_agent_watch().await;
        self.worker(&record.id).await
    }

    pub(super) async fn message_inner(
        &self,
        worker_id: &str,
        text: String,
        sender: MessageSender,
    ) -> Result<WorkerRecord, String> {
        self.message_inner_with_kind(worker_id, text, sender, None)
            .await
    }

    pub(super) async fn message_inner_with_kind(
        &self,
        worker_id: &str,
        text: String,
        sender: MessageSender,
        kind: Option<InboxKind>,
    ) -> Result<WorkerRecord, String> {
        if text.trim().is_empty() {
            return Err("the worker message is empty".to_string());
        }
        let record = self.worker(worker_id).await?;
        if record.status == WorkerStatus::Cancelled {
            return Err(
                "a cleaned worker cannot accept new work; review its retained branch".to_string(),
            );
        }
        if audit_finished(&record) {
            return Err(audit_finished_error(&record));
        }
        if record.compacting {
            return Err(
                "wait for the worker's compaction to finish before messaging it".to_string(),
            );
        }
        let previous_inbox = record.inbox.clone();
        let mut delivered_text = format!("{}\n{text}", sender.header());
        // A prompt to an idle implementation worker first brings a checkout
        // that has no commits of its own up to the lead tip.
        // Branches team_integrate merged in since the last message come
        // next, after that fast-forward note (plan ca7f2177 decision 6).
        if let Some(note) = record.integration_note.as_deref() {
            delivered_text = format!("{note}\n{delivered_text}");
        }
        if let Some(note) = self.fast_forward_note(worker_id, kind).await {
            delivered_text = format!("{note}\n{delivered_text}");
        }
        let (busy, idle, steer_pending, sent) = {
            let live = self.live.lock().await;
            let live = live
                .get(worker_id)
                .ok_or_else(|| format!("worker '{worker_id}' is not running; resume it first"))?;
            live.admit_session_command(worker_id)?;
            let busy = live.busy.clone();
            let steer_pending = live.steer_pending.clone();
            let idle = !busy.load(Ordering::SeqCst);
            let kind = kind.unwrap_or(if idle {
                InboxKind::Prompt
            } else {
                InboxKind::Steer
            });
            self.update_worker(worker_id, |worker| {
                append_inbox(
                    worker,
                    InboxEntry {
                        sender,
                        kind,
                        text: text.clone(),
                        at_ms: now_key(),
                    },
                );
            })
            .await;
            // Persist the receipt before the command can end another turn.
            if let Err(err) = self.persist().await {
                self.update_worker(worker_id, |worker| {
                    worker.inbox = previous_inbox.clone();
                })
                .await;
                let _ = self.persist().await;
                return Err(err);
            }
            if idle {
                busy.store(true, Ordering::SeqCst);
            }
            let command = if idle {
                SessionCommand::Prompt {
                    text: delivered_text,
                    images: Vec::new(),
                }
            } else {
                SessionCommand::Steer {
                    text: delivered_text,
                    images: Vec::new(),
                }
            };
            // A steer ends the current turn at its next break and drives a
            // follow-up turn: mark the wait before the command can land, so the
            // pump never reads the steered turn end as a finished turn.
            if !idle {
                steer_pending.store(true, Ordering::SeqCst);
            }
            let result = live.session.send(command).await;
            (busy, idle, steer_pending, result)
        };
        if let Err(err) = sent {
            if idle {
                busy.store(false, Ordering::SeqCst);
            }
            if !idle {
                // The steer never reached the session: there is no follow-up
                // turn to wait for.
                steer_pending.store(false, Ordering::SeqCst);
            }
            self.update_worker(worker_id, |worker| worker.inbox = previous_inbox)
                .await;
            let _ = self.persist().await;
            return Err(format!("could not message the worker: {err}"));
        }
        self.update_worker(worker_id, |worker| {
            worker.status = if worker.fixer_finding_id.is_some() {
                WorkerStatus::Fixing
            } else {
                WorkerStatus::Working
            };
            worker.pending = None;
            // A delivered message starts the worker over: a stale failure is
            // no longer the record's truth.
            worker.error = None;
            // The integration note went out with this message.
            if worker.integration_note == record.integration_note {
                worker.integration_note = None;
            }
        })
        .await;
        self.persist().await?;
        // `record` was read before this message joined the inbox.
        if message_can_show_drift(&record, sender) {
            self.spawn_drift_check(worker_id, &text).await;
        }
        self.worker(worker_id).await
    }

    /// The drift nudge (design §4.6): a delivered lead or user message that
    /// [`message_can_show_drift`] lets through and that Laya reads, together
    /// with the worker's step, a tier above both the worker's own and the tier
    /// Laya gave that step at dispatch nudges the lead — in the background, so
    /// it never blocks or fails the message. Comparing the step too is what
    /// keeps a message that only narrows the step from reading as new work.
    /// Off in routing mode `off` (no classifier calls) and when nudges are
    /// disabled.
    async fn spawn_drift_check(&self, worker_id: &str, text: &str) {
        let settings = self
            .routing
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if settings.mode == RoutingMode::Off || !settings.nudges {
            return;
        }
        if text.split_whitespace().count() < settings.min_words {
            return;
        }
        let Some(classifier) = self
            .classifier
            .as_ref()
            .and_then(|slot| slot.read().unwrap_or_else(|e| e.into_inner()).clone())
        else {
            return;
        };
        // The pre-checks run without detaching: a worker without a routing
        // record, already nudged, or on the top enabled tier never spends
        // a classifier call on drift. The enabled set is built from this
        // worker's own model, so a nudge never suggests the model it runs.
        let (enabled, worth_asking, plan_id, plan_step, laya_tier) = {
            let records = self.records.lock().await;
            let Some(worker) = records.iter().find(|worker| worker.id == worker_id) else {
                return;
            };
            let Some(routing) = worker.routing.as_ref() else {
                return;
            };
            let enabled = self.direct_nudge_tiers(worker.model.as_deref());
            (
                enabled,
                routing.nudged.is_none()
                    && next_tier_above(enabled, &final_tier(worker)).is_some(),
                worker.plan_id.clone(),
                worker.plan_step,
                routing.laya_tier.clone(),
            )
        };
        if !worth_asking {
            return;
        }
        // The step text is classified with the message: a message that only
        // narrows the step must not read as new work. A record whose plan step
        // is gone falls back to the message alone; the dispatch tier still
        // gates it, and without either there is nothing to compare.
        let step_text = plan_id.as_deref().zip(plan_step).and_then(|(plan_id, step)| {
            self.board().and_then(|board| {
                board
                    .get(plan_id)
                    .ok()
                    .and_then(|plan| plan.steps.get(step).map(|board_step| board_step.text.clone()))
            })
        });
        if step_text.is_none() && laya_tier.is_none() {
            return;
        }
        let records = self.records.clone();
        let signals = self.signals.clone();
        let routing_log_path = self.routing_log_path.clone();
        let permit = self.routing_permit.clone();
        let route_knn = self.route_knn.clone();
        let worker_id = worker_id.to_string();
        let message: String = text.chars().take(TEXT_MAX_CHARS).collect();
        let text = step_text
            .as_deref()
            .map_or_else(|| message.clone(), |step| drift_text(step, &message));
        let mode = settings.mode;
        tokio::spawn(async move {
            // The same 3 s timeout and one-at-a-time permit as dispatch,
            // without holding the merge lock: a message never waits on
            // Laya. A record without a dispatch label classifies the step
            // alone first, once, under the same budget.
            let classified = async {
                let _permit = permit.acquire().await;
                let step_tier = match laya_tier {
                    Some(tier) => tier,
                    None => classify_dispatch(
                        classifier.as_ref(),
                        route_knn.as_deref(),
                        step_text.as_deref()?,
                        enabled,
                        &settings,
                    )
                    .await?
                    .tier?
                    .to_string(),
                };
                let decision = classify_dispatch(
                    classifier.as_ref(),
                    route_knn.as_deref(),
                    &text,
                    enabled,
                    &settings,
                )
                .await?;
                Some((step_tier, decision))
            };
            let (step_tier, decision) =
                match tokio::time::timeout(std::time::Duration::from_secs(3), classified).await {
                    Ok(Some(classified)) => classified,
                    _ => return,
                };
            if !decision.cleared {
                return;
            }
            let Some(to_tier) = decision.tier else {
                return;
            };
            // Above the worker's tier AND above the tier the step was given at
            // dispatch: reading no harder than the step a message narrows adds
            // no work. The worker's own tier is re-checked by `claim_nudge`.
            if !tier_is_above(&step_tier, to_tier) {
                return;
            }
            let Some(claim) =
                claim_nudge(&records, &worker_id, enabled, mode, Some(to_tier)).await
            else {
                return;
            };
            let detail = format!(
                "this got harder (step plus message reads as {}, {:.2}, above the step's {})",
                decision.label, decision.confidence, step_tier
            );
            deliver_nudge(
                &signals,
                &routing_log_path,
                &worker_id,
                &claim,
                "drift",
                &detail,
                "",
            );
        });
    }

    /// Pause the worker's current turn without ending its session.
    pub async fn pause(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        {
            let live = self.live.lock().await;
            let live = live
                .get(worker_id)
                .ok_or_else(|| format!("worker '{worker_id}' is not running"))?;
            live.admit_session_command(worker_id)?;
            live.session
                .send(SessionCommand::Interrupt)
                .await
                .map_err(|err| format!("could not pause the worker: {err}"))?;
        }
        self.update_worker(worker_id, |worker| {
            worker.status = WorkerStatus::Paused;
            worker.pending = None;
        })
        .await;
        self.persist().await?;
        self.worker(worker_id).await
    }

    /// Interrupt the worker's current turn but keep the session open.
    pub async fn interrupt(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        {
            let live = self.live.lock().await;
            let live = live
                .get(worker_id)
                .ok_or_else(|| format!("worker '{worker_id}' is not running"))?;
            live.admit_session_command(worker_id)?;
            live.session
                .send(SessionCommand::Interrupt)
                .await
                .map_err(|err| format!("could not interrupt the worker: {err}"))?;
        }
        self.update_worker(worker_id, |worker| {
            worker.status = WorkerStatus::Interrupted;
        })
        .await;
        self.persist().await?;
        self.worker(worker_id).await
    }

    /// Stop and detach a worker. The worktree and `wt/agent-*` branch stay for
    /// audit; `resume` can reattach the saved transcript later. A worker that
    /// was not already stopped has reached a terminal status, so its `outcome`
    /// row (design §4.7) is appended beside the record.
    ///
    /// A reported audit of the stopped worker is closed with it (plan
    /// aa4903ac), and the board is told to refresh.
    pub async fn stop(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        self.stop_dropping_checks(worker_id)
            .await
            .map(|(record, _)| record)
    }

    /// [`TeamRuntime::stop`], also saying what happened to the worker's check
    /// run (plan f8088ffd step 25): a stopped worker can no longer merge, so
    /// its queued run leaves the machine's line and its running one is
    /// cancelled (commands killed, nothing recorded, the next run starts). A
    /// remote worker's run is left alone: its commands run on the node.
    pub(super) async fn stop_dropping_checks(
        &self,
        worker_id: &str,
    ) -> Result<(WorkerRecord, Option<super::check_run::CheckRunDrop>), String> {
        let record = self.stop_locked(worker_id).await?;
        let dropped = if record.remote.is_none() {
            self.check_runs.cancel(worker_id)
        } else {
            None
        };
        self.close_audits_of(worker_id, false).await;
        self.signal_board_changed();
        Ok((record, dropped))
    }

    async fn stop_locked(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        let before = self.worker(worker_id).await?;
        let record = self.stop_inner(worker_id).await?;
        if !matches!(before.status, WorkerStatus::Stopped) {
            // A hand reroute is a learning in every mode, so a rerouted
            // worker's outcome row is written even off; the nudge row is
            // Laya-derived and keeps the `logs_routing` gate.
            if logs_label(&record, self.routing_mode()) {
                if let Some(row) = outcome_row(&record, "stopped") {
                    self.append_dispatch_routing_row(&row);
                }
            }
            if logs_routing(&record, self.routing_mode()) {
                if let Some(row) = nudge_ignored_row(&record) {
                    self.append_dispatch_routing_row(&row);
                }
            }
        }
        Ok(record)
    }

    pub(super) async fn stop_inner(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        // A stopped audit no longer waits for its agent.
        self.disarm_audit_launch(worker_id);
        let record = self.worker(worker_id).await?;
        if record.status == WorkerStatus::Cancelled {
            return Err("a cleaned worker has no checkout to stop".to_string());
        }
        if matches!(record.status, WorkerStatus::Merged | WorkerStatus::Merging) {
            return Err("a merged worker cannot be stopped".to_string());
        }
        let preserve_downshift_finding = record.reroutes.last().is_some_and(|row| {
            matches!(
                row,
                DispatchRoutingRow::LeadReroute {
                    from_tier,
                    to_tier,
                    nudged: true,
                    ..
                } if NUDGE_LADDER.iter().position(|tier| tier == from_tier)
                    > NUDGE_LADDER.iter().position(|tier| tier == to_tier)
            )
        });
        self.update_worker(worker_id, |worker| {
            worker.status = WorkerStatus::Stopped;
            worker.pending = None;
            if !preserve_downshift_finding {
                worker.fixer_finding_id = None;
            }
            worker.compacting = false;
        })
        .await;
        let live = self.live.lock().await.remove(worker_id);
        if let Some(mut live) = live {
            let snapshot = live.session.snapshot().await.ok();
            live.abort();
            if let Some(snapshot) = snapshot {
                self.update_worker(worker_id, |worker| {
                    if !snapshot.transcript.messages.is_empty() {
                        worker.transcript = Arc::new(snapshot.transcript.clone());
                        worker.used_tokens = snapshot.used_tokens;
                        worker.max_tokens = snapshot.max_tokens;
                        if worker.model_id.is_none() {
                            worker.model_id = snapshot_model(&snapshot);
                        }
                    } else if worker.transcript.messages.is_empty() && worker.brief_sent {
                        worker.transcript = Arc::new(Transcript {
                            messages: vec![mnemo::provider::Message::user_text(
                                kickoff_message(worker).to_string(),
                            )],
                        });
                    }
                })
                .await;
            }
            if let Err(error) = self.close_session_for_cleanup(&live.session).await {
                let message = format!("could not close worker session: {error}");
                live.cleanup_retry_only = true;
                self.live.lock().await.insert(worker_id.to_string(), live);
                self.update_worker(worker_id, |worker| {
                    worker.error = Some(message.clone());
                })
                .await;
                self.persist().await?;
                return Err(message);
            }
        }
        self.persist().await?;
        self.worker(worker_id).await
    }

    /// Reattach a stopped/interrupted worker from its saved transcript. The
    /// session comes back idle; the lead then sends it a message.
    pub async fn resume(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        self.resume_keeping_on(worker_id, false, None).await
    }

    /// [`Self::resume`] with `team_resume`'s `keep_changes` and optional
    /// `host`: `"local"` continues a worker from another host on this
    /// computer, from the hub's shadow checkout (plan 9a2f4b67, step 5).
    pub(super) async fn resume_keeping_on(
        &self,
        worker_id: &str,
        keep_changes: bool,
        host: Option<&str>,
    ) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        self.proving_guard(worker_id)?;
        // A Claude Code agent worker has no session to reattach: the lead
        // continues it with its own agent, and Mnemo finishes it when that agent ends.
        if let Some(refusal) = agent_resume_refusal(&self.worker(worker_id).await?) {
            return Err(refusal);
        }
        // Only a worker that can be resumed at all moves to this computer.
        Box::pin(self.rehome_local(worker_id, host)).await?;
        Box::pin(self.resume_session(worker_id, keep_changes)).await
    }

    /// Re-prepare a remote worker's node checkout (keeping anything the node
    /// still has) from the last synced tip and return the record that names
    /// it; a local record comes back as it is.
    async fn rehome_remote_checkout(
        &self,
        worker_id: &str,
        record: WorkerRecord,
    ) -> Result<WorkerRecord, String> {
        let Some(remote) = record.remote.clone() else {
            return Ok(record);
        };
        let server = self
            .remote
            .server()
            .ok_or_else(|| format!("host '{}' is not connected", remote.node_name))?;
        if self.remote.host(&remote.node_id).is_err() {
            return Err(format!(
                "host '{}' is no longer paired; pass host \"local\" to continue worker '{worker_id}' here",
                remote.node_name
            ));
        }
        if !server.is_connected(&remote.node_id) {
            return Err(format!(
                "host '{}' is not connected; resume worker '{worker_id}' when it is back, or pass host \"local\" to continue here",
                remote.node_name
            ));
        }
        let base = remote
            .synced_tip
            .clone()
            .or_else(|| record.base_commit.clone())
            .unwrap_or_default();
        let mut refreshed = self
            .remote
            .prepare_checkout(&remote.node_id, &record.branch, &base, true)
            .await?;
        refreshed.synced_tip = remote.synced_tip.clone();
        self.update_worker(worker_id, |worker| {
            worker.remote = Some(refreshed.clone());
        })
        .await;
        self.persist().await?;
        self.worker(worker_id).await
    }

    /// Apply `team_resume`'s `host` to a remote worker: only `"local"` is
    /// accepted, and it moves the worker back here from its last synced commit.
    ///
    /// The sync is best-effort: when the host is offline the shadow checkout
    /// stays at its last state, which is still the best copy this computer has.
    async fn rehome_local(&self, worker_id: &str, host: Option<&str>) -> Result<(), String> {
        let Some(host) = host else {
            return Ok(());
        };
        if host != "local" {
            return Err("team_resume's host only takes \"local\"".to_string());
        }
        let record = self.worker(worker_id).await?;
        let Some(remote) = record.remote.as_ref() else {
            return Ok(());
        };
        // A session still running on the host owns the node checkout: moving
        // the record here under it would split the worker in two.
        if self.live.lock().await.contains_key(worker_id) {
            return Err(format!(
                "worker '{worker_id}' is still running on host '{}'; stop it first, then resume it with host \"local\"",
                remote.node_name
            ));
        }
        // A worker the resume refuses anyway stays where it is, so the
        // refusal reads the same and nothing moved.
        if matches!(
            record.status,
            WorkerStatus::Cancelled | WorkerStatus::Merged | WorkerStatus::Merging
        ) || audit_finished(&record)
            || !record.worktree.is_dir()
        {
            return Ok(());
        }
        // The worker will run on this computer, so it needs one of this
        // computer's slots: asked before it moves, so a refusal leaves the
        // record on its host.
        let active = self.active_workers_for_slots().await;
        let slots = self.persistence.slots.load(Ordering::SeqCst);
        if active >= slots {
            return Err(format!("all {slots} worker slots are busy"));
        }
        let _ = self.sync_remote(worker_id).await;
        // After the sync, which records the tip it copied.
        let moved = self.worker(worker_id).await?.remote;
        self.update_worker(worker_id, |worker| worker.remote = None)
            .await;
        if let Err(error) = self.persist().await {
            // The saved state still names the host: so must the record.
            self.update_worker(worker_id, |worker| worker.remote = moved)
                .await;
            return Err(error);
        }
        Ok(())
    }

    /// Refuse a Mnemo session on a handed-back worker whose checkout has
    /// uncommitted changes (plan ee73bd2f decision 3): the agent the lead
    /// launched may still be writing there. The worker is left as it is
    /// (Interrupted) and the lead gets a notice naming the checkout and the
    /// recovery calls. `keep_changes` (the external lead's explicit choice)
    /// allows the takeover.
    pub(super) async fn handed_back_takeover_refusal(
        &self,
        record: &WorkerRecord,
        keep_changes: bool,
    ) -> Result<(), String> {
        if record.handed_back.is_none() || keep_changes {
            return Ok(());
        }
        if !self.worker_checkout_dirty(record).await {
            return Ok(());
        }
        let refusal = agent_watch::handed_back_dirty_refusal(record);
        self.notify_lead(
            format!("handed-back-dirty:{}:{}", record.id, unix_ms()),
            refusal.clone(),
        );
        Err(refusal)
    }


    /// Move a worker onto the lead's `tier`/`model`/`reasoning_effort` choice
    /// and resume it there with its transcript: the path `team_resume` with a
    /// choice takes, and the one Mnemo takes itself for a usage-limited worker
    /// in routing mode auto. The choice resolves through the ladder (an empty
    /// or unavailable tier folds down); an effort alone keeps the worker's
    /// model; the tier the choice resolved to is stamped once the switch is
    /// made.
    ///
    /// A tier (with no pinned model) that runs as a Claude Code agent while
    /// Claude Code leads hands the step to the lead's agent instead, through
    /// [`Self::hand_to_agent_locked`].
    pub(super) async fn resume_on_tier(
        &self,
        worker_id: &str,
        source: ChangeSource,
        choice: ResumeChoice<'_>,
    ) -> Result<TierResume, String> {
        let ResumeChoice {
            tier,
            model,
            reasoning_effort,
            keep_changes,
            host,
        } = choice;
        let pinned = model.is_some();
        let model = self.lead_model_choice(tier, model);
        let _guard = self.merge_lock.lock().await;
        self.proving_guard(worker_id)?;
        // A Claude Code agent worker has no session to reroute: the lead
        // continues it with its own agent, and Mnemo finishes it when that agent ends.
        if let Some(refusal) = agent_resume_refusal(&self.worker(worker_id).await?) {
            return Err(refusal);
        }
        // Only a worker that can be resumed at all moves to this computer, and
        // it moves before a hand-off, so `host: "local"` hands it to the lead's
        // own agent here.
        Box::pin(self.rehome_local(worker_id, host)).await?;
        if let (false, Some(tier)) = (pinned, tier) {
            // Boxed: this resume path already runs on a deep future.
            if let Some(handed) =
                Box::pin(self.hand_to_agent_locked(worker_id, tier, source)).await?
            {
                return Ok(handed);
            }
        }
        Box::pin(self.resume_on_tier_locked_keeping(
            worker_id,
            tier,
            model?,
            reasoning_effort,
            source,
            keep_changes,
        ))
        .await
        .map(TierResume::switched)
    }

    /// The SSH connection a hand-off of a worker on a host starts its Claude
    /// Code session on: only the one linked to its host right now, since the
    /// link is the user's standing approval and an unlink withdraws it (the
    /// checkout's `ssh` is a display copy and never consulted). `Ok(None)` for
    /// a local worker; an error when the host has none.
    fn handoff_ssh(&self, record: &WorkerRecord) -> Result<Option<String>, String> {
        let Some(remote) = record.remote.as_ref() else {
            return Ok(None);
        };
        self.live_ssh_link(&remote.node_id)
            .map(Some)
            .ok_or_else(|| no_ssh_link_error(&remote.node_name))
    }

    /// The SSH connection the host `node_id` is linked to right now, if any.
    pub(super) fn live_ssh_link(&self, node_id: &str) -> Option<String> {
        self.remote.host(node_id).ok().and_then(|node| node.ssh)
    }

    /// Why the step of `record` cannot be handed to a Claude Code agent now,
    /// for the automatic paths (escalation, usage limit), which then switch
    /// its model instead: a worker on a host without a linked SSH connection,
    /// the agent cap, or — for a local worker — another agent worker waiting
    /// for its launch.
    pub(super) async fn agent_handoff_blocked(&self, record: &WorkerRecord) -> Option<String> {
        if let Err(error) = self.handoff_ssh(record) {
            return Some(error);
        }
        self.agent_launch_refusal_for(Some(&record.id), record.remote.is_some())
            .await
    }

    /// The Claude Code agent `tier` hands a worker to, with the tier's agent
    /// effort: `Some` only while Claude Code is the attached external lead,
    /// for a Mnemo implementation worker (never an audit, never a worker that
    /// already runs as an agent), on a tier that carries `claude_agent`.
    pub(super) fn agent_handoff_target(
        &self,
        record: &WorkerRecord,
        tier: &str,
    ) -> Option<(String, Option<String>)> {
        if record.kind == "audit" || record.claude_agent.is_some() || !self.external_lead_attached()
        {
            return None;
        }
        let ladder = self.tier_ladder();
        let rung = ladder.get(tier)?;
        Some((rung.claude_agent.clone()?, rung.claude_agent_effort.clone()))
    }

    /// The read-only Claude Code agent `tier` hands an audit to on the lead's
    /// `team_resume` (plan c0387e12): `Some` only while Claude Code is the
    /// attached external lead, for a Mnemo audit on this computer that has
    /// not reported, on a tier that carries `claude_agent`.
    fn audit_handoff_target(
        &self,
        record: &WorkerRecord,
        tier: &str,
    ) -> Option<(String, Option<String>)> {
        if record.kind != "audit"
            || record.claude_agent.is_some()
            || record.remote.is_some()
            || audit_finished(record)
            || !self.external_lead_attached()
        {
            return None;
        }
        let ladder = self.tier_ladder();
        let rung = ladder.get(tier)?;
        Some((rung.claude_agent.clone()?, rung.claude_agent_effort.clone()))
    }

    /// Hand a Mnemo worker's step to the external lead's Claude Code agent
    /// as it moves onto `tier` (plan e52e0be1 decision 5): stop its session
    /// through the stop path, keep its record, branch, worktree, commits,
    /// findings and review history, make it an agent worker on `tier`
    /// (Working), and return the `claude_agent` block whose prompt says where
    /// the previous worker stopped. `Ok(None)` when the move is no hand-off
    /// ([`Self::agent_handoff_target`]), so the caller switches models as
    /// before. The caller holds the merge lock; closing is re-checked here.
    ///
    /// A worker on a host (plan 5e64ccd5) gets no launch token: its record
    /// takes the host's linked SSH connection and the answer is the
    /// `claude_session` block the lead starts its session with there. Without
    /// a linked connection the hand-off is refused before anything changes.
    pub(super) async fn hand_to_agent_locked(
        &self,
        worker_id: &str,
        tier: &str,
        source: ChangeSource,
    ) -> Result<Option<TierResume>, String> {
        if self.persistence.closed.load(Ordering::SeqCst) {
            return Err(CLOSING_RESUME_ERROR.to_string());
        }
        let record = self.worker(worker_id).await?;
        let target = if record.kind == "audit" {
            // Only the lead's own resume moves an audit onto an agent tier;
            // escalation leaves audits alone, as before.
            (source == ChangeSource::Lead)
                .then(|| self.audit_handoff_target(&record, tier))
                .flatten()
        } else {
            self.agent_handoff_target(&record, tier)
        };
        let Some((agent, effort)) = target else {
            return Ok(None);
        };
        let ssh = self.handoff_ssh(&record)?;
        let remote = record.remote.is_some();
        if let Some(refusal) = self
            .agent_launch_refusal_for(Some(worker_id), remote)
            .await
        {
            return Err(refusal);
        }
        let previous = session_model_spec(&record).to_string();
        let row = DispatchRoutingRow::LeadReroute {
            ts: unix_ms(),
            worker_id: worker_id.to_string(),
            plan_id: record.plan_id.clone().unwrap_or_default(),
            step: record.plan_step.map_or(0, |step| step + 1),
            from_tier: final_tier(&record),
            to_tier: tier.to_string(),
            from_model: record.model.clone(),
            to_model: Some(format!("claude-code/{agent}")),
            status: status_name(record.status),
            review_rounds: record.review_rounds,
            fix_rounds: record.fix_rounds,
            nudged: source == ChangeSource::Escalation,
        };
        self.stop_inner(worker_id).await?;
        self.update_worker(worker_id, |worker| {
            worker.claude_agent = Some(agent.clone());
            worker.claude_agent_effort = effort.clone();
            worker.tier = Some(tier.to_string());
            worker.status = WorkerStatus::Working;
            worker.error = None;
            // An agent runs it again: a hand-back on record is over.
            worker.handed_back = None;
            // The new launch prompt carries a fresh one-time token; a session
            // on a host takes the host's SSH connection instead.
            if let Some(checkout) = worker.remote.as_mut() {
                checkout.ssh = ssh.clone();
                worker.launch_token = None;
            } else {
                worker.launch_token = Some(fresh_launch_token());
            }
            worker.reroutes.push(row.clone());
            if let Some(routing) = worker.routing.as_mut() {
                routing.nudged = None;
            }
        })
        .await;
        self.persist().await?;
        // A fresh launch prompt: no earlier approval carries over.
        self.disarm_audit_launch(worker_id);
        // Audit switches are not training labels.
        if record.kind != "audit" {
            self.append_reroute_row(&row, source, None);
        }
        let worker = self.worker(worker_id).await?;
        if remote {
            let mut block = claude_session_block(&worker)
                .ok_or_else(|| format!("worker '{worker_id}' has no Claude Code session"))?;
            // The continue prompt's tail after the remote prompt.
            let full = agent_continue_prompt(&worker, &previous);
            let tail = full.strip_prefix(&agent_prompt(&worker)).unwrap_or_default();
            block["prompt"] = json!(format!("{}{tail}", remote_agent_prompt(&worker)));
            return Ok(Some(TierResume {
                worker,
                claude_agent: None,
                claude_session: Some(block),
            }));
        }
        let mut block = claude_agent_block(&worker)
            .ok_or_else(|| format!("worker '{worker_id}' has no Claude Code agent"))?;
        // An audit starts its read-only audit afresh: the block's own audit
        // prompt, with nothing to continue.
        if worker.kind != "audit" {
            block["prompt"] = json!(with_launch_token(
                agent_continue_prompt(&worker, &previous),
                worker.launch_token.as_deref(),
            ));
        }
        Ok(Some(TierResume {
            worker,
            claude_agent: Some(block),
            claude_session: None,
        }))
    }

    /// `team_resume` with host `"local"` on an agent worker placed on a host
    /// (plan 5e64ccd5): while it has no Claude Code session there, move it to
    /// this computer from its last synced commit and answer the local
    /// `claude_agent` block, with a fresh launch token, the lead launches its
    /// Agent with. Refused while a session is registered or found on the host
    /// (it may still be writing the node checkout), and while another local
    /// agent worker waits for its launch.
    pub(super) async fn relocate_agent_local(&self, worker_id: &str) -> Result<TierResume, String> {
        let _guard = self.merge_lock.lock().await;
        if self.persistence.closed.load(Ordering::SeqCst) {
            return Err(CLOSING_RESUME_ERROR.to_string());
        }
        self.proving_guard(worker_id)?;
        let record = self.worker(worker_id).await?;
        let Some(remote) = record.remote.as_ref() else {
            return Err(format!("worker '{worker_id}' already runs on this computer"));
        };
        if record.claude_agent_id.is_some() || record.claude_session.is_some() {
            return Err(format!(
                "worker '{worker_id}' has a Claude Code session on host '{}'; stop it, mark the run with team_agent_done, then resume with host \"local\".",
                remote.node_name
            ));
        }
        if !agent_watch::waits_for_agent(&record) {
            return Err(agent_resume_refusal(&record).unwrap_or_else(|| {
                format!("worker '{worker_id}' does not wait for a Claude Code session")
            }));
        }
        if let Some(refusal) = self.agent_launch_refusal(Some(worker_id)).await {
            return Err(refusal);
        }
        Box::pin(self.rehome_local(worker_id, Some("local"))).await?;
        if self.worker(worker_id).await?.remote.is_some() {
            return Err(format!(
                "worker '{worker_id}' could not move to this computer: its checkout here is missing"
            ));
        }
        self.agent_watch.forget(worker_id);
        self.issue_launch_token(worker_id).await?;
        let worker = self.worker(worker_id).await?;
        let block = claude_agent_block(&worker)
            .ok_or_else(|| format!("worker '{worker_id}' has no Claude Code agent"))?;
        let _ = self.signals.send(super::BoardSignal::Changed);
        Ok(TierResume {
            worker,
            claude_agent: Some(block),
            claude_session: None,
        })
    }

    /// Tell the external lead that Mnemo moved a worker onto a tier that runs
    /// as a Claude Code agent on its own (auto escalation, usage-limit
    /// resume), with the block to launch. `lead_in` opens the notice, when
    /// the cause has more to say.
    pub(super) fn notify_agent_handoff(&self, handed: &TierResume, lead_in: Option<&str>) {
        let worker = &handed.worker;
        if let (Some(block), Some(remote)) = (&handed.claude_session, worker.remote.as_ref()) {
            let opening = lead_in.map(|text| format!("{text}\n")).unwrap_or_default();
            // The block is only handed on while the host is still linked.
            if self.live_ssh_link(&remote.node_id).is_none() {
                self.notify_lead(
                    format!("agent-handoff:{}:{}", worker.id, worker.generation),
                    format!(
                        "{opening}Worker {id} moved to a Claude Code agent tier: {text}.",
                        id = worker.id,
                        text = unlinked_session_text(&remote.node_name),
                    ),
                );
                return;
            }
            self.notify_lead(
                format!("agent-handoff:{}:{}", worker.id, worker.generation),
                format!(
                    "{opening}Worker {id} moves to a Claude Code session on host {node}; start it over SSH connection '{ssh}' with the claude_session block from its last answer.\n{block}",
                    id = worker.id,
                    node = remote.node_name,
                    ssh = remote.ssh.as_deref().unwrap_or_default(),
                ),
            );
            return;
        }
        let tier = worker.tier.as_deref().unwrap_or("its tier");
        let block = handed
            .claude_agent
            .as_ref()
            .map(Value::to_string)
            .unwrap_or_default();
        let opening = lead_in.map(|text| format!("{text}\n")).unwrap_or_default();
        self.notify_lead(
            format!("agent-handoff:{}:{}", worker.id, worker.generation),
            format!(
                "{opening}{id} moved to tier {tier}, which runs as a Claude Code agent: launch your Agent with this block; Mnemo finishes the worker when the agent ends.\n{block}",
                id = worker.id
            ),
        );
    }

    /// [`Self::resume_on_tier`] for a caller that holds the merge lock, has
    /// asked the proving guard and refused agent workers, with `model`
    /// already resolved from the choice by `lead_model_choice`.
    pub(super) async fn resume_on_tier_locked(
        &self,
        worker_id: &str,
        tier: Option<&str>,
        model: Option<String>,
        reasoning_effort: Option<String>,
        source: ChangeSource,
    ) -> Result<WorkerRecord, String> {
        self.resume_on_tier_locked_keeping(worker_id, tier, model, reasoning_effort, source, false)
            .await
    }

    /// [`Self::resume_on_tier_locked`]; `keep_changes` lets the Mnemo model
    /// take over a handed-back worker's dirty checkout.
    async fn resume_on_tier_locked_keeping(
        &self,
        worker_id: &str,
        tier: Option<&str>,
        model: Option<String>,
        reasoning_effort: Option<String>,
        source: ChangeSource,
        keep_changes: bool,
    ) -> Result<WorkerRecord, String> {
        // An effort alone keeps the worker's model.
        let model = match model {
            Some(model) => Some(model),
            None => self.worker(worker_id).await.ok().and_then(|w| w.model),
        };
        let changed = self
            .change_model_locked_keeping(worker_id, model, reasoning_effort, source, keep_changes)
            .await;
        match (changed, tier) {
            (Ok(_), Some(tier)) => {
                self.record_tier(worker_id, tier).await;
                self.worker(worker_id).await
            }
            (changed, _) => changed,
        }
    }

    pub(super) async fn resume_inner(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        Box::pin(self.resume_session(worker_id, false)).await
    }

    /// [`Self::resume_inner`]; `keep_changes` lets the Mnemo model take over
    /// a handed-back worker's dirty checkout. A session that starts clears
    /// the hand-back on record.
    async fn resume_session(
        &self,
        worker_id: &str,
        keep_changes: bool,
    ) -> Result<WorkerRecord, String> {
        if self.persistence.closed.load(Ordering::SeqCst) {
            return Err(CLOSING_RESUME_ERROR.to_string());
        }
        let live_idle = {
            let live = self.live.lock().await;
            match live.get(worker_id) {
                Some(live) => {
                    live.admit_session_command(worker_id)?;
                    Some(!live.busy.load(Ordering::SeqCst))
                }
                None => None,
            }
        };
        // `shutdown` marks the runtime closed and drains the live map without
        // the merge lock, so it may have started while this waited on the
        // live map: decide again before the fast path touches the record.
        if self.persistence.closed.load(Ordering::SeqCst) {
            return Err(CLOSING_RESUME_ERROR.to_string());
        }
        if let Some(idle) = live_idle {
            let record = self.worker(worker_id).await?;
            // A failed worker whose session is still alive and idle is
            // recoverable in place: the lead can keep the same model with
            // `team_message`, or retry on another one through a resume that
            // respawns the session.
            if idle && record.status == WorkerStatus::Failed {
                self.update_worker(worker_id, |worker| {
                    worker.status = WorkerStatus::Idle;
                    worker.error = None;
                    worker.pending = None;
                })
                .await;
                // Snapshot the resumed record before the save: a `Finished`
                // event still draining from the failed turn can otherwise
                // turn this resume's result back into `NeedsYou`.
                let resumed = self.worker(worker_id).await?;
                self.persist().await?;
                return Ok(resumed);
            }
            return Err(format!(
                "worker '{worker_id}' is already running; team_message it to continue"
            ));
        }
        // A remote worker counts against its host's slots, not this
        // computer's; the host is gated again below.
        let record = self.worker(worker_id).await?;
        if record.remote.is_none() {
            let active = self.active_workers_for_slots().await;
            let slots = self.persistence.slots.load(Ordering::SeqCst);
            if active >= slots {
                return Err(format!("all {slots} worker slots are busy"));
            }
        }
        if record.status == WorkerStatus::Cancelled {
            return Err(
                "a cleaned worker cannot be resumed; review its retained branch".to_string(),
            );
        }
        if matches!(record.status, WorkerStatus::Merged | WorkerStatus::Merging) {
            return Err("a merged worker cannot be resumed".to_string());
        }
        if audit_finished(&record) {
            return Err(audit_finished_error(&record));
        }
        if !record.worktree.is_dir() {
            return Err(format!(
                "the worker's worktree is missing: {}",
                record.worktree.display()
            ));
        }
        self.handed_back_takeover_refusal(&record, keep_changes)
            .await?;
        // A remote worker's session lives in its node checkout: re-prepare it
        // (keeping anything the node still has) from the last synced tip before
        // spawning there.
        let record = Box::pin(self.rehome_remote_checkout(worker_id, record)).await?;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let check_commands = super::check_run::worker_scope_commands(&self.workspace_root);
        let session = self
            .spawn_worker_session(WorkerSessionSpec {
                model: record.model.clone(),
                reasoning_effort: record.reasoning_effort.clone(),
                worktree: record.worktree.clone(),
                resume: Some((*record.transcript).clone()),
                kind: record.kind.clone(),
                trace_identity: Self::worker_trace_identity(&record),
                pinned_task: Some(
                    record
                        .opening_prompt
                        .clone()
                        .unwrap_or_else(|| record.brief.clone()),
                ),
                check_commands: check_commands.clone(),
                remote: record.remote.clone(),
            })
            .await?;
        let busy = Arc::new(AtomicBool::new(false));
        let receiver = session.events();
        let strikes = Arc::new(Mutex::new(route_question::Strikes::new(NUDGE_STRIKE_LIMIT)));
        let steer_pending = Arc::new(AtomicBool::new(false));
        let pump = tokio::spawn(pump_worker(
            worker_id.to_string(),
            generation,
            session.clone(),
            receiver,
            self.events.clone(),
            busy.clone(),
            self.messages.clone(),
            self.records.clone(),
            self.usage.clone(),
            self.save_lock.clone(),
            self.pricing.clone(),
            self.merge_lock.clone(),
            check_commands,
            self.persistence.clone(),
            self.routing_log_path.clone(),
            self.routing.clone(),
            self.signals.clone(),
            strikes.clone(),
            steer_pending.clone(),
            self.models.clone(),
            self.tiers.clone(),
            self.live.clone(),
            self.fail_next_close.clone(),
            self.board(),
            self.proof_ctx(),
            self.usage_limits(),
        ));
        {
            // Decided under the live lock: `shutdown` marks the runtime closed
            // before it takes this lock to close every session, so a session
            // that lands here after the mark would never be closed.
            let mut live = self.live.lock().await;
            if self.persistence.closed.load(Ordering::SeqCst) {
                drop(live);
                pump.abort();
                let _ = session.close().await;
                return Err(CLOSING_RESUME_ERROR.to_string());
            }
            live.insert(
                worker_id.to_string(),
                LiveWorker {
                    session,
                    busy,
                    pump,
                    cleanup_retry_only: false,
                    strikes,
                    steer_pending,
                },
            );
        }
        self.update_worker(worker_id, |worker| {
            worker.status = WorkerStatus::Idle;
            worker.generation = generation;
            worker.pending = None;
            worker.error = None;
            worker.compacting = false;
            // A Mnemo model runs it now: a hand-back on record is over.
            worker.handed_back = None;
            let model = session_model_spec(worker).to_string();
            note_model(worker, &model);
        })
        .await;
        self.persist().await?;
        self.worker(worker_id).await
    }

    /// Move a worker to another model (and reasoning effort), keeping its
    /// transcript, branch, and worktree. A WORKING worker switches live at
    /// its next request: the call in flight finishes on the old model, the
    /// next one serves on the new one — no stop, no restart. An audit that
    /// delivered its report is locked; an audit that has not reported
    /// switches like any worker (its switches are never routing training
    /// labels). An idle live session is
    /// restarted on the new model; a stopped, interrupted, or failed one
    /// is resumed on it; a worker whose brief never reached a session is
    /// started with it.
    ///
    /// A switch that moves the model appends a `lead_reroute` or
    /// `user_reroute` row (design §4.7) — by [`source`] — carrying the
    /// route before and after, in every routing mode: a hand-moved model is
    /// always a learning (decided 2026-11-04). It repoints the record's
    /// tier at the destination tier (`None` for a custom model) and clears
    /// a pending nudge (the nudge was answered by a hand, not by Laya). A
    /// same-tier switch logs with `from_tier == to_tier` and never counts
    /// as an override; an effort-only change logs nothing.
    pub async fn change_model(
        &self,
        worker_id: &str,
        model: Option<String>,
        reasoning_effort: Option<String>,
        source: ChangeSource,
    ) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        self.proving_guard(worker_id)?;
        // A Claude Code agent worker has no session to reroute: the lead
        // continues it with its own agent, and Mnemo finishes it when that agent ends.
        if let Some(refusal) = agent_worker_refusal(&self.worker(worker_id).await?) {
            return Err(refusal);
        }
        self.change_model_locked(worker_id, model, reasoning_effort, source)
            .await
    }

    pub(super) async fn change_model_locked(
        &self,
        worker_id: &str,
        model: Option<String>,
        reasoning_effort: Option<String>,
        source: ChangeSource,
    ) -> Result<WorkerRecord, String> {
        self.change_model_locked_keeping(worker_id, model, reasoning_effort, source, false)
            .await
    }

    /// [`Self::change_model_locked`]; `keep_changes` lets the Mnemo model
    /// take over a handed-back worker's dirty checkout (plan ee73bd2f
    /// decision 3), which is refused otherwise.
    async fn change_model_locked_keeping(
        &self,
        worker_id: &str,
        model: Option<String>,
        reasoning_effort: Option<String>,
        source: ChangeSource,
        keep_changes: bool,
    ) -> Result<WorkerRecord, String> {
        let record = self.worker(worker_id).await?;
        if record.status == WorkerStatus::Cancelled {
            return Err("a cleaned worker cannot change its model".to_string());
        }
        if matches!(record.status, WorkerStatus::Merged | WorkerStatus::Merging) {
            return Err("a merged worker cannot change its model".to_string());
        }
        if audit_finished(&record) {
            return Err(audit_finished_error(&record));
        }
        self.validate_model(&model, &reasoning_effort)?;
        // A remote session can only switch to a model its node's catalog knows
        // (the node refuses an unknown model instead of defaulting); push the
        // hub's catalog and wait until the node applied it.
        if let Some(remote) = record.remote.as_ref() {
            let server = self
                .remote
                .server()
                .ok_or_else(|| format!("host '{}' is not connected", remote.node_name))?;
            if !server.is_connected(&remote.node_id) {
                return Err(format!("host '{}' is not connected", remote.node_name));
            }
            Box::pin(
                self.remote
                    .ensure_catalog(&server.node(&remote.node_id), &remote.node_name),
            )
            .await?;
        }
        // Decided before anything changes, so a refused worker keeps its
        // model and stays Interrupted.
        self.handed_back_takeover_refusal(&record, keep_changes)
            .await?;
        let from_spec = session_model_spec(&record).to_string();
        let nudged = record
            .routing
            .as_ref()
            .and_then(|routing| routing.nudged.clone());
        // The record keeps its reroute either way (team.json bookkeeping),
        // and the calibration log gets it too: a hand-moved model is a
        // learning in every routing mode (decided 2026-11-04).
        let requested = model.as_deref().filter(|spec| !spec.trim().is_empty());
        if self.worker_is_busy(worker_id).await {
            // Live switch — no stop, no restart: the provider request in
            // flight finishes on the old model; the worker's next request
            // serves on the new one. The kernel emits its model_changed
            // agent event once the new model serves, and the pump re-points
            // `model_id` from it. Moving a working worker to routing
            // (model: None) needs the restart path below — refuse it.
            let Some(spec) = model.clone() else {
                return Err(format!(
                    "worker '{worker_id}' is working; a live model switch needs a model; stop the worker to move it to routing"
                ));
            };
            let reroute =
                self.reroute_row(&record, &from_spec, requested, source, nudged.as_deref());
            let switched = {
                let live = self.live.lock().await;
                let live = live
                    .get(worker_id)
                    .ok_or_else(|| format!("worker '{worker_id}' is not running"))?;
                live.admit_session_command(worker_id)?;
                live.session
                    .set_model(&spec, reasoning_effort.clone())
                    .await
            };
            let new_model_id = match switched {
                Ok(ModelSwitch::NextRequest { model: served })
                | Ok(ModelSwitch::CompactsFirst { model: served }) => served,
                Err(error) => {
                    return Err(format!(
                        "could not switch worker '{worker_id}' to '{spec}': {error}"
                    ));
                }
            };
            self.update_worker(worker_id, |worker| {
                worker.model = model.clone();
                // Never erase an already-observed id that already matches
                // the new model: the new model's events may have been
                // pumped before this update (the pin landed mid-turn, or
                // the target was already serving) — an unconditional clear
                // could leave the record without its correct id, with no
                // later event left to repair it.
                if worker.model_id.as_deref() != Some(new_model_id.as_str()) {
                    worker.model_id = None;
                }
                worker.reasoning_effort = reasoning_effort.clone();
                if let Some(row) = &reroute {
                    worker.tier = reroute_destination(row);
                    worker.reroutes.push(row.clone());
                    if let Some(routing) = worker.routing.as_mut() {
                        routing.nudged = None;
                    }
                }
                let model = session_model_spec(worker).to_string();
                note_model(worker, &model);
            })
            .await;
            self.persist().await?;
            if reroute.is_some() {
                // A reroute resets the nudge budget (design §4.6): the
                // strike counter starts over on the new tier. The stopped
                // path below drops the live worker; its replacement on
                // resume builds a fresh counter.
                if let Some(live) = self.live.lock().await.get(worker_id) {
                    live.strikes.lock().await.reset();
                }
            }
            if record.kind != "audit" && source != ChangeSource::FixDownshift {
                if let Some(row) = reroute.as_ref() {
                    self.append_reroute_row(row, source, None);
                }
            }
            return self.worker(worker_id).await;
        }
        if self.live.lock().await.contains_key(worker_id) {
            self.stop_inner(worker_id).await?;
        }
        let reroute = self.reroute_row(&record, &from_spec, requested, source, nudged.as_deref());
        self.update_worker(worker_id, |worker| {
            worker.model = model.clone();
            worker.model_id = None;
            worker.reasoning_effort = reasoning_effort.clone();
            if let Some(row) = &reroute {
                worker.tier = reroute_destination(row);
                worker.reroutes.push(row.clone());
                if let Some(routing) = worker.routing.as_mut() {
                    routing.nudged = None;
                }
            }
            let model = session_model_spec(worker).to_string();
            note_model(worker, &model);
        })
        .await;
        self.persist().await?;
        if record.kind != "audit" && source != ChangeSource::FixDownshift {
            if let Some(row) = reroute.as_ref() {
                self.append_reroute_row(row, source, None);
            }
        }
        let record = self.worker(worker_id).await?;
        if !record.brief_sent {
            if !record.worktree.is_dir() {
                return Err(format!("worker '{worker_id}' has no recoverable worktree"));
            }
            // A session that starts clears the hand-back on record.
            return self.start_worker(record).await;
        }
        // The takeover was decided above.
        Box::pin(self.resume_session(worker_id, true)).await
    }

    /// Compact a quiescent worker. Blocked or stopped sessions are resumed once.
    pub async fn compact(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        self.proving_guard(worker_id)?;
        let mut record = self.worker(worker_id).await?;
        // A Claude Code agent worker has no session to compact: the lead
        // continues it with its own agent, and Mnemo finishes it when that agent ends.
        if let Some(refusal) = agent_resume_refusal(&record) {
            return Err(refusal);
        }
        if record.compacting {
            return Err(format!("worker '{worker_id}' is already compacting"));
        }
        if audit_finished(&record) {
            return Err(audit_finished_error(&record));
        }
        if record.status == WorkerStatus::NeedsYou && self.live.lock().await.contains_key(worker_id)
        {
            self.stop_inner(worker_id).await?;
            record = self.worker(worker_id).await?;
        }
        if !self.live.lock().await.contains_key(worker_id) {
            if !matches!(
                record.status,
                WorkerStatus::Stopped
                    | WorkerStatus::Interrupted
                    | WorkerStatus::Paused
                    | WorkerStatus::Completed
                    | WorkerStatus::Failed
                    | WorkerStatus::NeedsYou
                    | WorkerStatus::Idle
            ) {
                return Err(format!(
                    "worker '{worker_id}' cannot be compacted in its current state"
                ));
            }
            record = self.resume_inner(worker_id).await?;
        }
        let busy = {
            let live = self.live.lock().await;
            let live = live
                .get(worker_id)
                .ok_or_else(|| format!("worker '{worker_id}' is not running"))?;
            live.admit_session_command(worker_id)?;
            if live.busy.swap(true, Ordering::SeqCst) {
                return Err(format!(
                    "worker '{worker_id}' is busy; compact it when it becomes idle"
                ));
            }
            live.busy.clone()
        };
        let previous = record;
        self.update_worker(worker_id, |worker| {
            worker.compacting = true;
            worker.status = WorkerStatus::Working;
            worker.error = None;
        })
        .await;
        if let Err(error) = self.persist().await {
            busy.store(false, Ordering::SeqCst);
            self.update_worker(worker_id, |worker| *worker = previous.clone())
                .await;
            let _ = self.persist().await;
            return Err(error);
        }
        let sent = {
            let live = self.live.lock().await;
            match live.get(worker_id) {
                Some(live) => Some(live.session.send(SessionCommand::Compact).await),
                None => None,
            }
        };
        let Some(sent) = sent else {
            busy.store(false, Ordering::SeqCst);
            self.update_worker(worker_id, |worker| *worker = previous.clone())
                .await;
            self.persist().await?;
            return Err(format!("worker '{worker_id}' stopped before compaction"));
        };
        if let Err(error) = sent {
            busy.store(false, Ordering::SeqCst);
            self.update_worker(worker_id, |worker| *worker = previous)
                .await;
            self.persist().await?;
            return Err(format!("could not compact the worker: {error}"));
        }
        self.worker(worker_id).await
    }
}
pub(super) async fn recover_worker(
    git: &dyn Git,
    root: &std::path::Path,
    worker: &mut WorkerRecord,
    other_worktrees: &[PathBuf],
    state_dir: &std::path::Path,
) -> Result<(), String> {
    worker.brief_sent = true;
    worker.compacting = false;
    let legacy_budget_pause = worker.error.as_deref().is_some_and(|error| {
        error.starts_with("worker token budget of ")
            || matches!(
                error,
                "increase the worker token budget before continuing"
                    | "increase the worker token budget before resuming"
            )
    });
    if legacy_budget_pause {
        worker.error = None;
        if worker.pending.is_none()
            && matches!(worker.status, WorkerStatus::NeedsYou | WorkerStatus::Failed)
        {
            worker.status = WorkerStatus::Interrupted;
        }
    }
    if worker.total_tokens == 0 && worker.used_tokens > 0 {
        worker.total_tokens = worker.used_tokens as u64;
        worker.prompt_tokens = worker.used_tokens as u64;
    }
    // A crash between detaching a merged pool and saving its cleared record
    // leaves a stale path on disk. The pool is already free; clear the record
    // during recovery and let TeamRuntime::open's existing persist save it.
    if worker.status == WorkerStatus::Merged && worker.error.is_none() {
        let detached_pool = match worker_checkout(root, worker) {
            Some(CheckoutKind::Pool(_)) => match validated_checkout(root, worker, other_worktrees) {
                Ok(Some(CheckoutKind::Pool(canonical))) => {
                    ensure_pool_checkout_registered(
                        git,
                        root.to_path_buf(),
                        canonical.clone(),
                    )
                    .await
                    .is_ok()
                        && git
                            .current_branch(&canonical)
                            .await
                            .is_ok_and(|branch| branch.is_none())
                        && git
                            .status(&canonical, Untracked::All)
                            .await
                            .is_ok_and(|status| status.is_empty())
                }
                _ => false,
            },
            _ => false,
        };
        if detached_pool {
            worker.worktree = PathBuf::new();
        }
    }
    if worker.status == WorkerStatus::Merging {
        let merge_head = git.merge_in_progress(root).await?;
        let lead_tip = phase3::tip(git, root).await?;
        let second_parent = git
            .resolve(root, &format!("{lead_tip}^2"))
            .await
            .ok()
            .flatten();
        let reviewed_tip = worker.review.as_ref().map(|review| review.tip.clone());
        let completed = reviewed_tip.is_some() && second_parent == reviewed_tip;
        if completed {
            let target = current_branch(git, root).await?;
            if target == "main" {
                return Err(
                    "an interrupted worker merge appears on main; inspect it before continuing"
                        .to_string(),
                );
            }
            phase3::require_clean_lead(git, root, "lead after completed merge").await?;
            if merge_head {
                git.reset_merge(root).await?;
                phase3::require_clean_lead(git, root, "lead after stale merge cleanup").await?;
            }
            let record = merge_record_from_git(git, root, worker, lead_tip, target).await?;
            worker.status = WorkerStatus::Merged;
            worker.merge = Some(record);
            worker.error = None;
            let pool = matches!(worker_checkout(root, worker), Some(CheckoutKind::Pool(_)));
            match cleanup_agent_worktree(git, root, worker, other_worktrees, state_dir).await {
                Ok(()) if pool => worker.worktree = PathBuf::new(),
                Ok(()) => {}
                Err(err) => {
                    worker.error = Some(format!("{RECOVERED_WORKTREE_CLEANUP_ERROR}: {err}"));
                }
            }
            return Ok(());
        }

        if merge_head {
            if !merge_conflicts_only(git, root).await? {
                worker.status = WorkerStatus::Conflict;
                worker.error = Some(
                    "the interrupted merge is retained because the lead has unrelated changes or no verifiable conflict-only state; inspect it before recovery"
                        .to_string(),
                );
                return Ok(());
            }
            git.merge_abort(root).await?;
            phase3::require_clean_lead(git, root, "lead after merge abort").await?;
            worker.status = WorkerStatus::Conflict;
            worker.error = Some(
                "the interrupted merge was aborted; resolve the conflict and review the worker tip again"
                    .to_string(),
            );
        } else {
            phase3::require_clean_lead(git, root, "lead after interrupted merge").await?;
            worker.status = WorkerStatus::Conflict;
            worker.error = Some(
                "the interrupted merge left no verifiable merge commit; inspect the lead and worker before retrying"
                    .to_string(),
            );
        }
        worker.review = None;
        worker.checks.clear();
        worker.merge = None;
        worker.fixer_finding_id = None;
    } else if worker.claude_agent.is_some()
        && matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing)
    {
        // A Claude Code agent worker has no Mnemo session to lose: its agent
        // may still run (or have finished, or still be about to launch)
        // outside Mnemo2. It stays at work and the agent watch follows it,
        // finishing it, or handing it back once its lead has been away for
        // the grace period while it is unlaunched or stalled (plan ee73bd2f).
    } else if matches!(
        worker.status,
        WorkerStatus::Dispatching
            | WorkerStatus::Working
            | WorkerStatus::NeedsYou
            | WorkerStatus::Fixing
    ) {
        worker.status = if worker.pending.is_some() {
            WorkerStatus::NeedsYou
        } else {
            WorkerStatus::Interrupted
        };
    }
    Ok(())
}

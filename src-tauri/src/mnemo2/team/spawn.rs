// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Worker provisioning and session start: model validation, the
//! worktree checkout, the guardrailed session spawn and failure
//! recording.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use mnemo::app::worktrees::{
    agent_short_id, current_branch, provision_agent_checkout, rollback_agent_checkout,
};
use mnemo::headless::{SessionCommand, SpawnOptions, Transcript};
use mnemo::provider::trace::{TraceActorKind, TraceIdentity};
use mnemo::{PermissionPolicy, route_question};

use mnemo::tool::agent::shell::validated_check_command;
use serde::Deserialize;

use crate::mnemo2::phase3;

use tokio::sync::Mutex;

use super::dispatch::PlanRef;
use super::guardrails::guardrails_for;
use super::lead_tools::worker_tool_tier;
use super::nudge::NUDGE_STRIKE_LIMIT;
use super::record::{
    fresh_launch_token, kickoff_message, note_model, session_model_spec, RemoteCheckout,
    WorkerRecord, WorkerStatus,
};
use super::routing::{logs_label, outcome_row, ClaudeAgentDispatch};
use super::pump::pump_worker;
use super::worker_session::{LocalWorkerSession, SharedWorkerSession};
use super::{LiveWorker, TeamRuntime};

/// The inputs one live worker session needs: where and on what it runs, its
/// transcript to resume from, its trace identity, and the task pinned into
/// its system head.
pub(crate) struct WorkerSessionSpec {
    /// The exact model spec, when the lead chose one.
    pub(crate) model: Option<String>,
    /// The chosen reasoning effort, when the lead chose one.
    pub(crate) reasoning_effort: Option<String>,
    /// The checkout the session is bound to.
    pub(crate) worktree: PathBuf,
    /// The saved transcript to resume from.
    pub(crate) resume: Option<Transcript>,
    /// `implementation` or `audit`, selecting the guardrails.
    pub(crate) kind: String,
    /// The worker's settled tier, selecting its host tools: a routine worker
    /// is offered `session_search` (plan 5d3e19ac), and a respawn from a new
    /// tier recomputes the set.
    pub(crate) tier: Option<String>,
    /// The trace identity every model call is attributed to.
    pub(crate) trace_identity: TraceIdentity,
    /// The task rendered into the system head for the session's whole life.
    pub(crate) pinned_task: Option<String>,
    /// Exact commands measured and accepted for automatic worker checks.
    pub(crate) check_commands: Arc<Vec<String>>,
    /// The node checkout the session runs in, when the worker was placed on a
    /// paired host; `None` runs it on this computer.
    pub(crate) remote: Option<RemoteCheckout>,
}

#[derive(Deserialize)]
struct CheckCommandsConfig {
    commands: Vec<String>,
}

/// Load the worker check allow-list from the lead's project root only.
pub(super) fn load_check_commands(workspace_root: &Path) -> Arc<Vec<String>> {
    let commands = std::fs::read_to_string(workspace_root.join(".coding/checks.toml"))
        .ok()
        .and_then(|text| parse_check_commands(&text).ok())
        .unwrap_or_default();
    Arc::new(commands)
}

/// The valid commands of a `.coding/checks.toml` text, in its order; an
/// invalid command is left out (and logged). `Err` says why a text that does
/// not parse was rejected.
pub(super) fn parse_check_commands(text: &str) -> Result<Vec<String>, String> {
    let config = toml::from_str::<CheckCommandsConfig>(text).map_err(|error| error.message().to_string())?;
    Ok(config
        .commands
        .into_iter()
        .filter_map(|command| match validated_check_command(&command) {
            Some(command) => Some(command.to_string()),
            None => {
                eprintln!("Mnemo2: ignoring invalid automatic check command {command:?}");
                None
            }
        })
        .collect())
}

/// The `[paths]` table of `.coding/checks.toml`: for an exact check command,
/// the repo-relative globs of the files that can affect it.
#[derive(Clone, Debug, Default)]
pub(super) struct CheckPaths {
    entries: Vec<(String, Vec<glob::Pattern>)>,
    /// Why the table was ignored, when it is malformed.
    pub(super) malformed: Option<String>,
}

impl CheckPaths {
    /// Whether no command has an entry (nothing can be skipped by path).
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The command's globs; `None` for a command without an entry, which
    /// always runs.
    pub(super) fn globs_for(&self, command: &str) -> Option<&[glob::Pattern]> {
        self.entries
            .iter()
            .find(|(entry, _)| entry == command)
            .map(|(_, globs)| globs.as_slice())
    }

    /// Whether any command's glob matches `path`.
    pub(super) fn any_matches(&self, path: &str) -> bool {
        self.entries
            .iter()
            .any(|(_, globs)| globs.iter().any(|glob| glob_matches(glob, path)))
    }
}

/// Whether `glob` matches the `/`-separated repo-relative `path`; `*` never
/// crosses a `/`, `**` does.
pub(super) fn glob_matches(glob: &glob::Pattern, path: &str) -> bool {
    glob.matches_with(
        path,
        glob::MatchOptions {
            case_sensitive: true,
            require_literal_separator: true,
            require_literal_leading_dot: false,
        },
    )
}

fn parse_check_paths(table: &toml::Value) -> Result<Vec<(String, Vec<glob::Pattern>)>, String> {
    let table = table
        .as_table()
        .ok_or_else(|| "[paths] is not a table".to_string())?;
    let mut entries = Vec::new();
    for (command, value) in table {
        let list = value
            .as_array()
            .ok_or_else(|| format!("[paths] entry {command:?} is not a list of globs"))?;
        let mut globs = Vec::new();
        for item in list {
            let text = item
                .as_str()
                .ok_or_else(|| format!("[paths] entry {command:?} has a non-string glob"))?;
            globs.push(
                glob::Pattern::new(text)
                    .map_err(|error| format!("[paths] glob {text:?} is invalid: {error}"))?,
            );
        }
        entries.push((command.clone(), globs));
    }
    Ok(entries)
}

/// Load `[paths]` from the lead's `.coding/checks.toml`. A missing table means
/// every command always runs; a malformed one is ignored whole and says why.
pub(super) fn load_check_paths(workspace_root: &Path) -> CheckPaths {
    let Some(value) = std::fs::read_to_string(workspace_root.join(".coding/checks.toml"))
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
    else {
        return CheckPaths::default();
    };
    let Some(table) = value.get("paths") else {
        return CheckPaths::default();
    };
    match parse_check_paths(table) {
        Ok(entries) => CheckPaths {
            entries,
            malformed: None,
        },
        Err(reason) => CheckPaths {
            entries: Vec::new(),
            malformed: Some(reason),
        },
    }
}

/// Who runs a check command: every check run (`Worker`), the lead check only
/// (`Lead`), or the lead check only when the human asked (`OnRequest`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckScope {
    Worker,
    Lead,
    OnRequest,
}

/// The `[scope]` table of `.coding/checks.toml`: for an exact check command,
/// the narrower scope it runs in. A command without an entry is a worker check.
#[derive(Clone, Debug, Default)]
pub(super) struct CheckScopes {
    entries: Vec<(String, CheckScope)>,
    /// Why the table was ignored, when it is malformed.
    pub(super) malformed: Option<String>,
}

impl CheckScopes {
    /// The command's scope; unlisted commands are worker checks.
    pub(super) fn scope_of(&self, command: &str) -> CheckScope {
        self.entries
            .iter()
            .find(|(entry, _)| entry == command)
            .map_or(CheckScope::Worker, |(_, scope)| *scope)
    }
}

fn parse_check_scopes(table: &toml::Value) -> Result<Vec<(String, CheckScope)>, String> {
    let table = table
        .as_table()
        .ok_or_else(|| "[scope] is not a table".to_string())?;
    let mut entries = Vec::new();
    for (command, value) in table {
        let scope = match value.as_str() {
            Some("lead") => CheckScope::Lead,
            Some("on_request") => CheckScope::OnRequest,
            _ => {
                return Err(format!(
                    "[scope] entry {command:?} must be \"lead\" or \"on_request\""
                ))
            }
        };
        entries.push((command.clone(), scope));
    }
    Ok(entries)
}

/// Load `[scope]` from the lead's `.coding/checks.toml`. A missing table makes
/// every command a worker check; a malformed one is ignored whole (the same
/// fail-safe: nothing is left out) and says why.
pub(super) fn load_check_scopes(workspace_root: &Path) -> CheckScopes {
    let Some(value) = std::fs::read_to_string(workspace_root.join(".coding/checks.toml"))
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
    else {
        return CheckScopes::default();
    };
    let Some(table) = value.get("scope") else {
        return CheckScopes::default();
    };
    match parse_check_scopes(table) {
        Ok(entries) => CheckScopes {
            entries,
            malformed: None,
        },
        Err(reason) => CheckScopes {
            entries: Vec::new(),
            malformed: Some(reason),
        },
    }
}

/// The lane every command without a `[lanes]` entry runs in: the checkout's
/// normal target folder, one command after another.
pub(super) const MAIN_LANE: &str = mnemo::tool::agent::run_checks::MAIN_LANE;

/// The `[lanes]` table of `.coding/checks.toml`: for an exact check command,
/// the lane it runs in. Commands in different lanes run at the same time; a
/// command without an entry runs in [`MAIN_LANE`].
#[derive(Clone, Debug, Default)]
pub(super) struct CheckLanes {
    entries: Vec<(String, String)>,
    /// Why the table was ignored, when it is malformed.
    pub(super) malformed: Option<String>,
}

impl CheckLanes {
    /// The command's lane; unlisted commands run in [`MAIN_LANE`].
    pub(super) fn lane_of(&self, command: &str) -> &str {
        self.entries
            .iter()
            .find(|(entry, _)| entry == command)
            .map_or(MAIN_LANE, |(_, lane)| lane.as_str())
    }
}

/// Whether `name` is a valid lane name: 1 to 32 of `[a-z0-9-]`.
fn valid_lane_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .chars()
            .all(|character| matches!(character, 'a'..='z' | '0'..='9' | '-'))
}

fn parse_check_lanes(table: &toml::Value) -> Result<Vec<(String, String)>, String> {
    let table = table
        .as_table()
        .ok_or_else(|| "[lanes] is not a table".to_string())?;
    let mut entries = Vec::new();
    for (command, value) in table {
        let lane = value
            .as_str()
            .filter(|lane| valid_lane_name(lane))
            .ok_or_else(|| {
                format!("[lanes] entry {command:?} must be a lane name of 1-32 characters a-z, 0-9 or -")
            })?;
        entries.push((command.clone(), lane.to_string()));
    }
    Ok(entries)
}

/// Load `[lanes]` from the lead's `.coding/checks.toml`. A missing table runs
/// every command in [`MAIN_LANE`]; a malformed one is ignored whole (the same
/// fail-safe: one command after another, as without lanes) and says why.
pub(super) fn load_check_lanes(workspace_root: &Path) -> CheckLanes {
    let Some(value) = std::fs::read_to_string(workspace_root.join(".coding/checks.toml"))
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
    else {
        return CheckLanes::default();
    };
    let Some(table) = value.get("lanes") else {
        return CheckLanes::default();
    };
    match parse_check_lanes(table) {
        Ok(entries) => CheckLanes {
            entries,
            malformed: None,
        },
        Err(reason) => CheckLanes {
            entries: Vec::new(),
            malformed: Some(reason),
        },
    }
}

impl TeamRuntime {
/// Stamp the resolved tier for a lead's explicit tier choice. An empty
    /// requested tier folds down exactly as it did for model selection.
    pub(super) async fn record_tier(&self, worker_id: &str, tier: &str) {
        let Ok((resolved, _)) = self.resolve_tier_choice(tier) else {
            return;
        };
        {
            let mut records = self.records.lock().await;
            match records.iter_mut().find(|w| w.id == worker_id) {
                Some(worker) if worker.tier.as_deref() != Some(resolved.as_str()) => {
                    worker.tier = Some(resolved);
                }
                _ => return,
            }
        }
        let _ = self.persist().await;
    }

    pub(super) fn validate_model(
        &self,
        model: &Option<String>,
        reasoning_effort: &Option<String>,
    ) -> Result<(), String> {
        // A model a usage limit took out is still configured: say why it is
        // refused instead of calling it unknown.
        if let Some(refusal) = model.as_deref().and_then(|spec| self.usage_limits.refusal(spec)) {
            return Err(refusal);
        }
        let models = self.current_models();
        let configured = match model {
            Some(spec) => Some(
                models
                    .iter()
                    .find(|configured| &configured.spec == spec)
                    .ok_or_else(|| {
                        format!("'{spec}' is not a configured model; choose one from team_dispatch's model list")
                    })?,
            ),
            None => None,
        };
        let Some(effort) = reasoning_effort else {
            return Ok(());
        };
        let Some(configured) = configured else {
            return Err(format!(
                "reasoning_effort '{effort}' needs an explicit model to apply to"
            ));
        };
        if configured.reasoning_efforts.is_empty() {
            return Err(format!(
                "'{}' does not support a reasoning effort; omit reasoning_effort",
                configured.spec
            ));
        }
        if !configured
            .reasoning_efforts
            .iter()
            .any(|allowed| allowed == effort)
        {
            return Err(format!(
                "'{}' does not support reasoning_effort '{effort}'; choose one of: {}",
                configured.spec,
                configured.reasoning_efforts.join(", ")
            ));
        }
        Ok(())
    }

    // One parameter per provisioning input the dispatch sites pass explicitly.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn provision_worker(
        &self,
        brief: String,
        opening_prompt: Option<String>,
        model: Option<String>,
        reasoning_effort: Option<String>,
        worker_id: Option<String>,
        review_risk: String,
        tier: Option<String>,
        plan: Option<PlanRef>,
    ) -> Result<WorkerRecord, String> {
        let base_ref = current_branch(&*self.git, &self.workspace_root).await.map_err(|err| {
            format!(
                "cannot dispatch a tracked worker: the selected project is not a usable Git checkout. Open the repository root (the folder containing .git), then retry. Git reported: {err}"
            )
        })?;
        // A worker's checkout must see the current plan, and the lead must
        // never commit its own bookkeeping by hand: commit it before the
        // checkout is created or reset. Never on main.
        if base_ref != "main" {
            phase3::commit_lead_bookkeeping(&*self.git, &self.workspace_root)
                .await
                .map_err(|err| format!("could not commit the lead's bookkeeping: {err}"))?;
        }
        // The lead names its workers (`ghostai0001`): that id is the name. A
        // generated id is opaque, so it shows as "Worker <short id>".
        let (id, name) = match worker_id {
            Some(id) => (id.clone(), id),
            None => {
                let seq = self.next_worker.fetch_add(1, Ordering::SeqCst);
                let millis = phase3::now_ms();
                let id = format!("{seq:08x}{millis:012x}");
                let name = format!("Worker {}", agent_short_id(&id));
                (id, name)
            }
        };
        let millis = phase3::now_ms();
        let _checkout_pool_guard = self.checkout_pool_lock.lock().await;
        self.release_idle_checkouts().await;
        let held = self.held_checkouts().await;
        let (worktree, branch) = provision_agent_checkout(
            &*self.git,
            self.workspace_root.clone(),
            id.clone(),
            base_ref,
            held,
        )
        .await?;
        let base_tip = phase3::tip(&*self.git, &worktree).await?;
        let record = WorkerRecord {
            id: id.clone(),
            inbox: Vec::new(),
            name,
            brief,
            opening_prompt,
            model,
            model_id: None,
            reasoning_effort,
            branch,
            worktree,
            remote: None,
            status: WorkerStatus::Dispatching,
            generation: 0,
            transcript: Arc::default(),
            saved_messages: 0,
            pending: None,
            used_tokens: 0,
            max_tokens: 0,
            brief_sent: false,
            read_back: false,
            compacting: false,
            total_tokens: 0,
            prompt_tokens: 0,
            completion_tokens: 0,
            cached_tokens: 0,
            requests: 0,
            cost_micros: None,
            agent_cost_micros: None,
            cost_notified_micros: 0,
            created_at_ms: millis,
            elapsed_ms: 0,
            turns: 0,
            last_activity_ms: millis,
            checks: Vec::new(),
            review_risk,
            review: None,
            review_rounds: 0,
            review_turns: None,
            fix_rounds: 0,
            audits: 0,
            session_searches: 0,
            models_used: Vec::new(),

            kind: "implementation".to_string(),
            audit_target: None,
            audit_tip: None,
            audit_previous: None,
            report_delivered: false,
            report: None,
            findings: Vec::new(),

            fixer_finding_id: None,
            merge: None,
            error: None,
            tool_errors: Vec::new(),
            plan_id: plan.as_ref().map(|plan| plan.plan_id.clone()),
            plan_step: plan.map(|plan| plan.step),
            tier,
            claude_agent: None,
            finish_dirty: Vec::new(),
            claude_agent_effort: None,
            claude_agent_id: None,
            claude_agent_transcript: None,
            claude_agent_run_floor: None,
            claude_agent_cost_floor: None,
            claude_agent_closed_at: None,
            handed_back: None,
            launch_token: None,
            claude_session: None,
            integrations: Vec::new(),
            integration_note: None,
            base_commit: Some(base_tip.clone()),
            routing: None,
            reroutes: Vec::new(),
            spec_warnings: Vec::new(),
            audit_violation: None,
        };
        self.records.lock().await.push(record.clone());
        if let Err(err) = self.persist().await {
            self.records.lock().await.retain(|worker| worker.id != id);
            let rollback = rollback_agent_checkout(
                &*self.git,
                self.workspace_root.clone(),
                id.clone(),
                record.worktree.clone(),
                base_tip,
            )
            .await;
            return Err(match rollback {
                Ok(()) => err,
                Err(rollback) => {
                    let error = format!(
                        "{err}; worker '{id}' retains its checkout because rollback was refused: {rollback}"
                    );
                    self.records.lock().await.push(WorkerRecord {
                        status: WorkerStatus::Failed,
                        error: Some(error.clone()),
                        ..record
                    });
                    let _ = self.persist().await;
                    error
                }
            });
        }
        Ok(record)
    }

    /// Hand a provisioned step to the lead's own Claude Code agent instead of
    /// a Mnemo session: the record claims the Claude Code model and the
    /// settled tier, goes `Working` with its brief already handed over, and
    /// no live session exists — the lead runs its own agent on the prompt
    /// in the dispatch answer, and `team_agent_done` closes the worker.
    pub(super) async fn start_agent_worker(
        &self,
        mut record: WorkerRecord,
        agent: ClaudeAgentDispatch,
    ) -> Result<WorkerRecord, String> {
        let model = format!("claude-code/{}", agent.model);
        record.claude_agent = Some(agent.model);
        record.claude_agent_effort = agent.effort;
        record.tier = Some(agent.tier);
        record.status = WorkerStatus::Working;
        record.brief_sent = true;
        record.compacting = false;
        // The dispatch answer's launch prompt carries a fresh one-time token.
        // A remote worker's session is started by the lead over SSH, which
        // Mnemo's PreToolUse gate never sees: its prompt carries the worker
        // marker instead and `team_agent_started` names the session.
        record.launch_token = if record.remote.is_some() {
            None
        } else {
            Some(fresh_launch_token())
        };
        record.claude_session = None;
        note_model(&mut record, &model);
        self.update_worker(&record.id, |worker| {
            worker.claude_agent = record.claude_agent.clone();
            worker.claude_agent_effort = record.claude_agent_effort.clone();
            worker.tier = record.tier.clone();
            worker.status = WorkerStatus::Working;
            worker.brief_sent = true;
            worker.compacting = false;
            worker.launch_token = record.launch_token.clone();
            worker.claude_session = None;
            note_model(worker, &model);
        })
        .await;
        self.persist().await?;
        // The worker waits for an agent the lead launches itself, and with no
        // `isolation` there is no WorktreeCreate claim to notice that launch.
        // The watcher runs the launch sweep (and the three-minute unfound
        // notice), so start it here, whoever dispatched.
        self.ensure_agent_watch().await;
        Ok(record)
    }

    pub(super) async fn start_worker(&self, record: WorkerRecord) -> Result<WorkerRecord, String> {
        // A remote worker counts against its host's slots, not this
        // computer's; the node-side spawn also re-checks them.
        if let Some(remote) = record.remote.as_ref() {
            Box::pin(self.start_remote_slot_gate(remote)).await?;
        } else {
            let active = self.active_workers_for_slots().await;
            let slots = self.persistence.slots.load(Ordering::SeqCst);
            if active >= slots {
                return Err(format!("all {slots} worker slots are busy"));
            }
        }
        let id = record.id.clone();
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.update_worker(&id, |worker| {
            worker.generation = generation;
            worker.status = WorkerStatus::Dispatching;
            worker.pending = None;
            worker.error = None;
            worker.compacting = false;
            let model = session_model_spec(worker).to_string();
            note_model(worker, &model);
        })
        .await;
        self.persist().await?;
        let check_commands = super::check_run::worker_scope_commands(&self.workspace_root);
        let session = match self
            .spawn_worker_session(WorkerSessionSpec {
                model: record.model.clone(),
                reasoning_effort: record.reasoning_effort.clone(),
                worktree: record.worktree.clone(),
                resume: Some((*record.transcript).clone()),
                kind: record.kind.clone(),
                tier: record.tier.clone(),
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
            .await
        {
            Ok(session) => session,
            Err(err) => {
                let error = format!(
                    "{err}; worker '{id}' retains its checkout; retry with the same worker ID"
                );
                self.fail_worker(&id, error.clone()).await;
                return Err(error);
            }
        };
        let busy = Arc::new(AtomicBool::new(true));
        let receiver = session.events();
        let strikes = Arc::new(Mutex::new(route_question::Strikes::new(NUDGE_STRIKE_LIMIT)));
        let steer_pending = Arc::new(AtomicBool::new(false));
        let pump = tokio::spawn(pump_worker(
            id.clone(),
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
        if let Err(err) = session
            .send(SessionCommand::Prompt {
                text: kickoff_message(&record).to_string(),
                images: Vec::new(),
            })
            .await
        {
            pump.abort();
            let _ = session.close().await;
            let error = format!(
                "could not send the opening prompt to worker '{id}': {err}; retry with the same worker ID"
            );
            self.fail_worker(&id, error.clone()).await;
            return Err(error);
        }
        self.live.lock().await.insert(
            id.clone(),
            LiveWorker {
                session,
                busy,
                pump,
                cleanup_retry_only: false,
                strikes,
                steer_pending,
            },
        );
        self.update_worker(&id, |worker| {
            worker.status = WorkerStatus::Working;
            worker.generation = generation;
            worker.brief_sent = true;
            worker.error = None;
            // A Mnemo model runs it now: a hand-back on record is over, so
            // team_agent_started no longer reclaims it (plan ee73bd2f).
            worker.handed_back = None;
        })
        .await;
        if let Err(err) = self.persist().await {
            let _ = self.stop_inner(&id).await;
            return Err(format!(
                "worker '{id}' accepted the brief but its ledger update failed: {err}; use the same worker ID and inspect team_status"
            ));
        }
        self.worker(&id).await
    }

    /// The trace identity for one worker (plan c3ba2b58 step B): built from
    /// its record at spawn, so every model call the worker makes is
    /// attributed to this worker, its plan, and its step. The agent and
    /// session ids are filled in by the spawn path; the plan step converts
    /// from the record's 0-based step to the plan's 1-based numbering.
    pub(super) fn worker_trace_identity(record: &WorkerRecord) -> TraceIdentity {
        TraceIdentity {
            actor_kind: TraceActorKind::Worker,
            agent_id: String::new(),
            session_id: String::new(),
            agent_name: record.name.clone(),
            worker_id: Some(record.id.clone()),
            plan_id: record.plan_id.clone(),
            plan_step: record.plan_step.map(|step| step as u32 + 1),
        }
    }

    /// Open one live worker session on this team's engine (the brief's
    /// spawn path): the guardrails match the worker `kind`, the worktree is
    /// bound to the session, and the trace identity attributes every model
    /// call to this worker (plan c3ba2b58 step B). The session's display
    /// name is the trace identity's `agent_name` — both are the worker
    /// record's name at every call site.
    pub(crate) async fn spawn_worker_session(
        &self,
        spec: WorkerSessionSpec,
    ) -> Result<SharedWorkerSession, String> {
        let WorkerSessionSpec {
            model,
            reasoning_effort,
            worktree,
            resume,
            kind,
            tier,
            trace_identity,
            pinned_task,
            check_commands,
            remote,
        } = spec;
        // An audit never gets `session_search`, whatever its tier.
        let host_tier = worker_tool_tier(&kind, tier.as_deref());
        if let Some(remote) = remote {
            // The session lives in the node's checkout; the hub's shadow
            // checkout is only a place to review and merge from.
            return Box::pin(self.remote.spawn_session(
                &remote,
                SpawnOptions {
                    name: Some(trace_identity.agent_name.clone()),
                    model,
                    reasoning_effort,
                    worktree: None,
                    check_commands: check_commands.as_ref().clone(),
                    permissions: Some(PermissionPolicy::OverridePermissions),
                    policy: None,
                    resume,
                    limits: None,
                    host_tools: self.worker_host_tools_for_tier(host_tier),
                    external_policy: None,
                    guardrails: Some(guardrails_for(&kind)),
                    trace_identity: Some(trace_identity),
                    pinned_task,
                    skip_turn_routing: true,
                },
            ))
            .await
            .map_err(|err| {
                format!(
                    "could not spawn the worker session on host '{}': {err}",
                    remote.node_name
                )
            });
        }
        let name = trace_identity.agent_name.clone();
        let session = self
            .engine()?
            .spawn(SpawnOptions {
                name: Some(name),
                model,
                reasoning_effort,
                worktree: Some(worktree),
                check_commands: check_commands.as_ref().clone(),
                permissions: Some(PermissionPolicy::OverridePermissions),
                policy: None,
                resume,
                limits: None,
                host_tools: self.worker_host_tools_for_tier(host_tier),
                external_policy: None,
                guardrails: Some(guardrails_for(&kind)),
                // Plan c3ba2b58 step B: the worker's trace identity, built
                // from its record — every model call the worker makes is
                // attributed to this worker, its plan, and its step.
                trace_identity: Some(trace_identity),
                // Plan 40eef714 step 2: the worker's whole task — the plan,
                // its step spec, and the lead's brief — pinned into the
                // system head so compaction and model switches never
                // summarize it away.
                pinned_task,
                // Plan 2ba2168a step 1: the worker's turns are never
                // classified by the per-prompt gate — Mnemo2 routes at
                // dispatch instead.
                skip_turn_routing: true,
            })
            .await
            .map_err(|err| format!("could not spawn the worker session: {err}"))?;
        Ok(Arc::new(LocalWorkerSession::new(session)))
    }

    /// Refuse to start a worker whose host has no free slot, and push the
    /// current model catalog before the session is spawned there.
    async fn start_remote_slot_gate(&self, remote: &RemoteCheckout) -> Result<(), String> {
        let server = self
            .remote
            .server()
            .ok_or_else(|| format!("host '{}' is not connected", remote.node_name))?;
        if !server.is_connected(&remote.node_id) {
            return Err(format!("host '{}' is not connected", remote.node_name));
        }
        let record = self.remote.host(&remote.node_id)?;
        let slots = self.remote.slots_of(&record).await;
        if self.remote.busy_on(&remote.node_id).await >= slots {
            return Err(format!(
                "all {slots} slots on host '{}' are busy",
                remote.node_name
            ));
        }
        self.remote
            .ensure_catalog(&server.node(&remote.node_id), &remote.node_name)
            .await
    }

    /// Mark a worker failed after its session could not spawn or resume.
    /// Failed-and-stopped is a terminal status (design §4.7): the worker's
    /// `outcome` row is appended once the record persists.
    pub(super) async fn fail_worker(&self, worker_id: &str, error: String) {
        self.update_worker(worker_id, |worker| {
            worker.status = WorkerStatus::Failed;
            worker.error = Some(error);
        })
        .await;
        let _ = self.persist().await;
        if let Ok(record) = self.worker(worker_id).await {
            // A failure is not terminal — the worker can still be resumed
            // on a stronger tier and take its nudge — so only the outcome
            // row, never nudge_ignored.
            if logs_label(&record) {
                if let Some(row) = outcome_row(&record, "failed") {
                    self.append_dispatch_routing_row(&row);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_checks(text: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("workspace");
        std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
        std::fs::write(root.path().join(".coding/checks.toml"), text).expect("checks.toml");
        root
    }

    /// `[scope]` marks a command lead or on_request; an unlisted one is a
    /// worker check.
    #[test]
    fn check_scopes_read_lead_and_on_request() {
        crate::mnemo2::test_budget::within_budget_sync("check_scopes_read_lead_and_on_request", move || {
            let root = write_checks(
                "commands = [\"a\", \"b\", \"c\"]\n[scope]\n\"a\" = \"lead\"\n\"b\" = \"on_request\"\n",
            );
            let scopes = load_check_scopes(root.path());
            assert!(scopes.malformed.is_none(), "{:?}", scopes.malformed);
            assert_eq!(scopes.scope_of("a"), CheckScope::Lead);
            assert_eq!(scopes.scope_of("b"), CheckScope::OnRequest);
            assert_eq!(scopes.scope_of("c"), CheckScope::Worker);
            assert_eq!(scopes.scope_of("unlisted"), CheckScope::Worker);
            let none = write_checks("commands = [\"a\"]\n");
            assert_eq!(load_check_scopes(none.path()).scope_of("a"), CheckScope::Worker);
        });
    }

    /// A bad value or a non-table ignores the whole table, with the reason:
    /// every command is then a worker check.
    #[test]
    fn a_malformed_scope_table_is_ignored_with_a_reason() {
        crate::mnemo2::test_budget::within_budget_sync("a_malformed_scope_table_is_ignored_with_a_reason", move || {
            let bad_value = write_checks(
                "commands = [\"a\"]\n[scope]\n\"a\" = \"lead\"\n\"b\" = \"sometimes\"\n",
            );
            let scopes = load_check_scopes(bad_value.path());
            let reason = scopes.malformed.as_deref().expect("a reason");
            assert!(reason.contains("\"b\""), "{reason}");
            assert_eq!(scopes.scope_of("a"), CheckScope::Worker, "the whole table is ignored");
            let not_table = write_checks("scope = \"lead\"\ncommands = [\"a\"]\n");
            let scopes = load_check_scopes(not_table.path());
            assert_eq!(scopes.malformed.as_deref(), Some("[scope] is not a table"));
        });
    }

    /// `[lanes]` names a command's lane; an unlisted one runs in "main".
    #[test]
    fn check_lanes_read_names() {
        crate::mnemo2::test_budget::within_budget_sync("check_lanes_read_names", move || {
            let root = write_checks(
                "commands = [\"a\", \"b\", \"c\"]\n[lanes]\n\"a\" = \"clippy\"\n\"b\" = \"node-2\"\n",
            );
            let lanes = load_check_lanes(root.path());
            assert!(lanes.malformed.is_none(), "{:?}", lanes.malformed);
            assert_eq!(lanes.lane_of("a"), "clippy");
            assert_eq!(lanes.lane_of("b"), "node-2");
            assert_eq!(lanes.lane_of("c"), MAIN_LANE);
            assert_eq!(lanes.lane_of("unlisted"), MAIN_LANE);
            let none = write_checks("commands = [\"a\"]\n");
            assert_eq!(load_check_lanes(none.path()).lane_of("a"), MAIN_LANE);
        });
    }

    /// A bad lane name or a non-table ignores the whole table, with the
    /// reason: every command then runs in "main".
    #[test]
    fn a_malformed_lanes_table_is_ignored_with_a_reason() {
        crate::mnemo2::test_budget::within_budget_sync("a_malformed_lanes_table_is_ignored_with_a_reason", move || {
            for bad in ["\"Clippy\"", "\"a/b\"", "\"\"", "1", &format!("\"{}\"", "x".repeat(33))] {
                let root = write_checks(&format!(
                    "commands = [\"a\", \"b\"]\n[lanes]\n\"a\" = \"clippy\"\n\"b\" = {bad}\n"
                ));
                let lanes = load_check_lanes(root.path());
                let reason = lanes.malformed.as_deref().expect("a reason");
                assert!(reason.contains("\"b\""), "{bad}: {reason}");
                assert_eq!(lanes.lane_of("a"), MAIN_LANE, "the whole table is ignored");
            }
            let not_table = write_checks("lanes = \"clippy\"\ncommands = [\"a\"]\n");
            let lanes = load_check_lanes(not_table.path());
            assert_eq!(lanes.malformed.as_deref(), Some("[lanes] is not a table"));
        });
    }
}

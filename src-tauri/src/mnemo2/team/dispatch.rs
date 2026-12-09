// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Dispatch: the one entry point that turns a lead task into a worker
//! session - the board-step check, dispatch-time routing, provisioning
//! and idempotent reuse.

use std::path::Path;
use std::sync::atomic::Ordering;

use mnemo::app::worktrees::{agent_branch, commits_missing, current_branch, fast_forward_checkout};
use mnemo::config::endpoints::TierLadder;
use mnemo::tool::ToolResult;

use crate::mnemo2::dispatch_routing::{
    DispatchRoutingDecision, DispatchRoutingRow, RoutingMode, RoutingSettings, text_sha256,
};
use crate::mnemo2::ledger;
use crate::mnemo2::phase3;

use serde_json::{json, Value};

use super::agent_watch::agent_refusal_retry_hint;
use super::lead_tools::{team_tool_error, worker_status_view};
use super::placement::{NodeChoice, Placement, PlacementRequest};
use super::record::{
    agent_prompt, audit_agent_prompt, remote_agent_prompt, session_name, validate_worker_id,
    with_launch_token, InboxKind, AUDIT_SUBAGENT_TYPE, MessageSender, WorkerRecord, WorkerRouting, WorkerStatus,
};
use super::routing::{ClaudeAgentDispatch, RoutedDispatch};
use super::TeamRuntime;

/// A boxed future: helpers that big async callers await return one so the
/// callers' state machines (and, in debug builds, their stack frames) stay small.
pub(super) type BoxFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// A plan and step a task is dispatched under (`step` is 0-based).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlanRef {
    pub(super) plan_id: String,
    pub(super) step: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DispatchSource {
    LeadTool,
    Ipc,
}

/// One dispatch request's knobs, threaded through the dispatch path together.
#[derive(Clone, Debug)]
pub(super) struct DispatchRequest {
    /// The lead's task-specific instructions.
    pub(super) brief: String,
    /// The requested tier, including `auto` where the mode offers it.
    pub(super) tier: Option<String>,
    /// Whether this implementation dispatch uses dispatch-time routing.
    pub(super) dispatch_routing: bool,
    /// Which public entry point supplied the dispatch.
    pub(super) source: DispatchSource,
    /// Who supplied the dispatch. Only the attached external lead's
    /// dispatches may be handed to a Claude Code agent tier; the in-app
    /// lead and the IPC form always start a Mnemo worker.
    pub(super) sender: MessageSender,
    /// The exact model spec, when the lead chose one.
    pub(super) model: Option<String>,
    /// The chosen reasoning effort, when the lead chose one.
    pub(super) reasoning_effort: Option<String>,
    /// The stable worker id, when the lead named one.
    pub(super) worker_id: Option<String>,
    /// The plan step the task belongs to, when it is on the board.
    pub(super) plan: Option<PlanRef>,
    /// The lead-assigned review risk.
    pub(super) review_risk: Option<String>,
    /// Whether the first turn reads the spec back and asks questions.
    pub(super) read_back: bool,
}

/// The training-corpus `Route` row for one dispatch classification: the
/// single construction shared by the inline path and the deferred
/// explicit-choice classification, so both write identical rows.
#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_route_row(
    ts: u64,
    worker_id: &str,
    plan_id: &str,
    step: usize,
    mode: RoutingMode,
    decision: Option<&DispatchRoutingDecision>,
    skip: Option<&str>,
    hint_tier: Option<&str>,
    cleared: bool,
    lead_tier: Option<&str>,
    ran_tier: Option<&str>,
    ran_model: Option<&str>,
    text: &str,
    settings: &RoutingSettings,
) -> DispatchRoutingRow {
    let text_sha256 = text_sha256(text);
    DispatchRoutingRow::Route {
        ts,
        worker_id: worker_id.to_string(),
        plan_id: plan_id.to_string(),
        step,
        mode,
        text_sha256,
        label: decision
            .map(|decision| decision.label.clone())
            .unwrap_or_default(),
        confidence: decision.map_or(0.0, |decision| decision.confidence),
        probabilities: decision
            .map(|decision| decision.probabilities.clone())
            .unwrap_or_default(),
        tier: hint_tier.map(str::to_string),
        threshold: settings.knn_min_share,
        cleared,
        lead_tier: lead_tier.map(str::to_string),
        ran_tier: ran_tier.map(str::to_string),
        ran_model: ran_model.map(str::to_string),
        text: text.to_string(),
        skip: skip.map(str::to_string),
        source: decision.map(|decision| decision.source.to_string()),
        knn_label: decision.and_then(|decision| decision.knn_label.clone()),
        knn_share: decision.and_then(|decision| decision.knn_share),
        knn_k: decision.and_then(|decision| decision.knn_k),
    }
}

/// The `LeadOverride` corpus row an explicit choice logs when it overrode a
/// tier the routing hint cleared: one construction shared by every dispatch
/// path, so the rows are identical. `lead_tier` is the tier the choice
/// resolved to (`custom` when it has none) and `requested_tier` the tier the
/// lead asked for when that differs.
#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_lead_override_row(
    ts: u64,
    worker_id: &str,
    plan_id: &str,
    step: usize,
    hint_tier: &str,
    lead_tier: Option<&str>,
    requested_tier: Option<&str>,
    confidence: f64,
) -> DispatchRoutingRow {
    DispatchRoutingRow::LeadOverride {
        ts,
        worker_id: worker_id.to_string(),
        plan_id: plan_id.to_string(),
        step,
        laya_tier: Some(hint_tier.to_string()),
        lead_tier: lead_tier.unwrap_or("custom").to_string(),
        requested_tier: requested_tier.map(str::to_string),
        confidence,
    }
}

/// What a `claude_agent` block tells the lead to do with it: launch the
/// agent; Mnemo registers it itself (the WorktreeCreate claim, or the launch
/// sweep) and finishes the worker when the agent ends.
pub(super) const CLAUDE_AGENT_INSTRUCTION: &str = "Launch the Agent with this block; Mnemo registers it by itself and follows it to its end. team_agent_done is only for marking a failed run or giving a fuller report.";

/// The `claude_agent` block of a dispatch answer: everything the lead's own
/// Claude Code agent needs to run the step — the model, the agent effort (or
/// `null`), the prepared worktree and branch, and the full self-contained
/// prompt ([`record::agent_prompt`]). `None` for an ordinary Mnemo worker and for
/// an agent worker placed on a host, whose session the lead starts over SSH
/// ([`claude_session_block`]).
pub(super) fn claude_agent_block(worker: &WorkerRecord) -> Option<Value> {
    worker.claude_agent.as_ref()?;
    if worker.remote.is_some() {
        return None;
    }
    if worker.kind == "audit" {
        // An audit runs as the plugin's read-only agent: its definition, not
        // the prompt, keeps it from writing (plan c0387e12).
        return Some(json!({
            "isolation": "worktree",
            "subagent_type": AUDIT_SUBAGENT_TYPE,
            "model": worker.claude_agent,
            "worktree": worker.worktree,
            "branch": worker.branch,
            "prompt": with_launch_token(claude_agent_full_prompt(worker), worker.launch_token.as_deref()),
            "effort": worker.claude_agent_effort,
            "instruction": CLAUDE_AGENT_INSTRUCTION,
        }));
    }
    Some(json!({
        // Claude Code's own isolation: Mnemo's WorktreeCreate hook hands the
        // agent this worker's warm checkout (plan 4d920eec).
        "isolation": "worktree",
        "model": worker.claude_agent,
        "worktree": worker.worktree,
        "branch": worker.branch,
        "prompt": with_launch_token(claude_agent_full_prompt(worker), worker.launch_token.as_deref()),
        "effort": worker.claude_agent_effort,
        "instruction": CLAUDE_AGENT_INSTRUCTION,
    }))
}

/// Where a `claude_agent` block's full prompt is written, under the project
/// root (plan 55ffe93e step 5): `.coding/tmp` is git-ignored.
pub(super) const AGENT_PROMPT_DIR: [&str; 3] = [".coding", "tmp", "agent-prompts"];

/// The file a worker's full agent prompt is written to, with the platform's
/// own separators so the path the agent is told reads as one.
pub(super) fn agent_prompt_file(root: &Path, worker_id: &str) -> std::path::PathBuf {
    let mut file = root.to_path_buf();
    file.extend(AGENT_PROMPT_DIR);
    file.push(format!("{worker_id}.md"));
    file
}

/// The short prompt a `claude_agent` block carries in place of the full one:
/// the launch token line, the worker, its checkout and branch, the rules the
/// full prompt opens with, and the file holding the full prompt.
pub(super) fn agent_pointer_prompt(worker: &WorkerRecord, file: &Path) -> String {
    let read_tools = format!(
        "Use Mnemo's read tools (memory_search with worker_id \"{id}\", search, search_read, graph_context, graph_impact) before Grep and wide reads; use no team_*, plan_*, memory_write or other writing Mnemo tool.",
        id = worker.id
    );
    let rules = if worker.kind == "audit" {
        format!(
            "You are Mnemo's read-only audit {id}. Your checkout is {checkout}, on branch {branch} at the audited tip. Change no file, create no file, commit nothing, never switch branches.",
            id = worker.id,
            checkout = worker.worktree.display(),
            branch = worker.branch,
        )
    } else {
        format!(
            "You are Mnemo worker {id}. Your shell starts in your checkout {checkout}, on branch {branch}; commit your work there. Never push, never use git stash, never merge, never switch branches.",
            id = worker.id,
            checkout = worker.worktree.display(),
            branch = worker.branch,
        )
    };
    with_launch_token(
        format!(
            "{rules}\n{read_tools}\n\nRead {file} with the Read tool before anything else: it is your complete brief.",
            file = file.display(),
        ),
        worker.launch_token.as_deref(),
    )
}

/// Write `full` (a `claude_agent` prompt without its launch token line) to
/// the worker's prompt file under `root`, replacing an earlier one, and point
/// `block`'s prompt at it. A failed write keeps the full prompt in the block,
/// so the agent still gets its brief.
pub(super) fn point_block_at_prompt_file(
    root: &Path,
    worker: &WorkerRecord,
    full: &str,
    block: &mut Value,
) {
    let file = agent_prompt_file(root, &worker.id);
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&file, full));
    match written {
        Ok(()) => block["prompt"] = json!(agent_pointer_prompt(worker, &file)),
        Err(error) => eprintln!(
            "team: could not write {}'s agent prompt to {}: {error}",
            worker.id,
            file.display()
        ),
    }
}

/// The full prompt of a worker's `claude_agent` block, without its launch
/// token line.
pub(super) fn claude_agent_full_prompt(worker: &WorkerRecord) -> String {
    if worker.kind == "audit" {
        audit_agent_prompt(worker)
    } else {
        agent_prompt(worker)
    }
}

/// What the lead tells the desktop app its remote Claude Code session is.
pub(super) const REMOTE_SESSION_BACKGROUND: &str = "Mnemo2 team worker. The prompt holds the plan step and its rules. Work only in this folder on its branch, commit there, never push or switch branches; end your turn with the report the prompt asks for.";

/// The `claude_session` block of a dispatch answer (plan 5e64ccd5): everything
/// the lead needs to start this agent worker's Claude Code session on its host
/// through the desktop app's SSH sessions — the connection, the node checkout
/// the session works in, and the full prompt ([`record::remote_agent_prompt`]).
/// `None` for a local agent worker and for a Mnemo worker: Mnemo never starts
/// the session itself and never launches `claude`.
pub(super) fn claude_session_block(worker: &WorkerRecord) -> Option<Value> {
    worker.claude_agent.as_ref()?;
    let remote = worker.remote.as_ref()?;
    let ssh = remote.ssh.as_deref()?;
    let title = match worker.plan_step {
        Some(step) => format!("Mnemo {}: plan step {}", worker.id, step + 1),
        None => format!("Mnemo {}", worker.id),
    };
    Some(json!({
        "target": "ssh",
        "host": ssh,
        "cwd": remote.path,
        "use_worktree": false,
        "context": "fresh",
        "initiation": "user_asked",
        "name": session_name(&worker.id),
        "title": title.chars().take(60).collect::<String>(),
        "model": worker.claude_agent,
        "effort": worker.claude_agent_effort,
        "wake_when_done": true,
        "background": REMOTE_SESSION_BACKGROUND,
        "prompt": remote_agent_prompt(worker),
        "worker_id": worker.id,
        "branch": worker.branch,
        "node": remote.node_name,
    }))
}

/// A dispatch answer: the compact worker entry next to the idempotent-reuse
/// flag. `data` keeps the whole record, as the single-worker answers do.
/// With `prompt_root`, the `claude_agent` block's full prompt is written to
/// the worker's prompt file there and the block carries the short pointer
/// prompt ([`point_block_at_prompt_file`]).
pub(super) fn dispatch_result(
    result: Result<(WorkerRecord, bool), String>,
    action: &str,
    mode: RoutingMode,
    prompt_root: Option<&Path>,
    explicit_model: bool,
    warnings: Vec<String>,
) -> ToolResult {
    match result {
        Ok((worker, reused)) => {
            let routing = worker.routing.as_ref();
            let requested = if explicit_model {
                None
            } else {
                routing.and_then(|routing| {
                    if routing.routed_by == "knn" || routing.routed_by == "laya" {
                        routing.hint_tier.as_deref()
                    } else {
                        routing.lead_tier.as_deref()
                    }
                })
            };
            let ran_tier = routing
                .and_then(|routing| routing.ran_tier.as_deref())
                .or(worker.tier.as_deref());
            let routing_note = match (requested, ran_tier) {
                (Some(requested), Some(ran))
                    if requested != ran && TierLadder::default().get(requested).is_some() =>
                {
                    Some(format!("{requested} has no model; ran on {ran}"))
                }
                _ => None,
            };
            let mut claude_agent = claude_agent_block(&worker);
            if let (Some(root), Some(block)) = (prompt_root, claude_agent.as_mut()) {
                point_block_at_prompt_file(root, &worker, &claude_agent_full_prompt(&worker), block);
            }
            let claude_session = claude_session_block(&worker);
            let mut result = json!({
                "worker": worker_status_view(&worker, false),
                "reused": reused,
                "routing_note": routing_note,
                "claude_agent": claude_agent.clone(),
                "warnings": warnings.clone(),
            });
            // Only a worker placed on a host carries the block: every other
            // answer stays byte-identical, so the key is absent, not null.
            if let Some(block) = &claude_session {
                result["claude_session"] = block.clone();
            }
            let output = serde_json::to_string(&json!({
                "action": action,
                "result": result,
            }))
            .unwrap_or_else(|_| action.to_string());
            let mut lines = Vec::new();
            if let Some(line) = dispatch_routing_line(mode, routing) {
                lines.push(line);
            }
            if let Some(note) = &routing_note {
                lines.push(note.clone());
            }
            if let Some(block) = &claude_session {
                lines.push(claude_session_line(&worker, block));
            }
            let output = if lines.is_empty() {
                output
            } else {
                format!("{output}\n{}", lines.join("\n"))
            };
            let data = serde_json::to_value(&worker).unwrap_or(Value::Null);
            let mut payload = json!({
                "worker": data,
                "reused": reused,
                "routing_note": routing_note,
                "claude_agent": claude_agent,
                "warnings": warnings,
            });
            if let Some(block) = claude_session {
                payload["claude_session"] = block;
            }
            ToolResult::success(output).with_data(payload)
        }
        Err(err) => team_tool_error(err),
    }
}

/// The dispatch answer's instruction for a worker placed on a host: how the lead
/// starts its Claude Code session there and reports the start back.
fn claude_session_line(worker: &WorkerRecord, block: &Value) -> String {
    let node = block["node"].as_str().unwrap_or_default();
    let ssh = block["host"].as_str().unwrap_or_default();
    format!(
        "{} runs on host {node} as a Claude Code session over SSH connection '{ssh}'. The user approved Claude workers on '{ssh}' by linking it: call start_session with the claude_session block's fields unchanged (target \"ssh\", host, cwd, use_worktree false, context \"fresh\", initiation \"user_asked\", name, title, model, effort, background, prompt, wake_when_done true), then call team_agent_started with worker_id and the session id start_session returned. Mnemo follows the session's transcript on the host and finishes the worker when the session ends its turn.",
        worker.id
    )
}

/// The one routing line of a dispatch answer, if any: what tier auto ran
/// on (every mode), or the routing hint when a cleared kNN vote disagreed
/// with the lead's explicit choice (hidden in mode off).
pub(super) fn dispatch_routing_line(
    mode: RoutingMode,
    routing: Option<&WorkerRouting>,
) -> Option<String> {
    let routing = routing?;
    // The dispatch-time ran tier: a later manual reroute may have moved the
    // worker to another tier, but what the dispatch ran is what this line
    // reports.
    let ran = routing.ran_tier.as_deref();
    match routing.routed_by.as_str() {
        "knn" => Some(format!(
            "Tier auto: ran on {} (learned from past work, share {:.2}).",
            ran.or(routing.hint_tier.as_deref()).unwrap_or("unknown"),
            routing.confidence.unwrap_or(0.0)
        )),
        "fallback" => Some(format!(
            "Tier auto: no clear routing hint; ran on the {} tier (fallback).",
            ran.or(routing.lead_tier.as_deref()).unwrap_or("fallback")
        )),
        "lead_override" if mode != RoutingMode::Off => Some(format!(
            "Routing hint: past similar steps finished at {} (share {:.2}); you chose {}.",
            routing.hint_tier.as_deref().unwrap_or("unknown"),
            routing.confidence.unwrap_or(0.0),
            routing
                .lead_tier
                .as_deref()
                .or(ran)
                .unwrap_or("a custom model")
        )),
        _ => None,
    }
}

/// Scan a plan document for its `## Acceptance scenarios` section.
///
/// Returns whether the section exists and how many observable bullets it
/// carries. The section runs from its level-2 heading to the next heading of
/// level 2 or above; a bullet is observable when its list-item text carries at
/// least eight characters of substance, so placeholders like `- x` do not
/// count.
fn acceptance_scenarios(doc: &str) -> (bool, usize) {
    let mut in_section = false;
    let mut found = false;
    let mut bullets = 0;
    for line in doc.lines() {
        let trimmed = line.trim();
        let level = trimmed.chars().take_while(|c| *c == '#').count();
        if level > 0 && trimmed[level..].starts_with(' ') {
            if level <= 2 {
                in_section = level == 2
                    && trimmed[level..]
                        .trim()
                        .eq_ignore_ascii_case("acceptance scenarios");
                found = found || in_section;
            }
            continue;
        }
        if !in_section {
            continue;
        }
        let text = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .map(str::trim)
            .unwrap_or("");
        if text.len() >= 8 {
            bullets += 1;
        }
    }
    (found, bullets)
}

/// Require observable acceptance scenarios before a high-risk dispatch.
/// Either the lead's `## Acceptance scenarios` bullets or a complete OpenSpec
/// `Scenario:` block under `## Spec changes` satisfies the requirement.
pub(super) fn require_acceptance_scenarios(plan_id: &str, doc: &str) -> Result<(), String> {
    let guidance = "add observable scenarios with plan_update add_acceptance_scenarios or spec_deltas, or dispatch with review_risk='standard'";
    let (found, bullets) = acceptance_scenarios(doc);
    if found && bullets > 0 {
        return Ok(());
    }

    let mut in_spec_changes = false;
    let mut in_scenario = false;
    let mut has_when = false;
    let mut has_then = false;
    for line in doc.lines() {
        let trimmed = line.trim();
        let level = trimmed.chars().take_while(|c| *c == '#').count();
        if level > 0 && trimmed[level..].starts_with(' ') {
            if in_scenario && has_when && has_then {
                return Ok(());
            }
            in_scenario = false;
            has_when = false;
            has_then = false;
            let heading = trimmed[level..].trim();
            if level <= 2 {
                in_spec_changes = level == 2 && heading.eq_ignore_ascii_case("spec changes");
            } else if in_spec_changes && heading.starts_with("Scenario:") {
                in_scenario = true;
            }
            continue;
        }
        if !in_spec_changes || !in_scenario {
            continue;
        }
        let Some(text) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        else {
            continue;
        };
        if let Some(value) = text.trim().strip_prefix("**WHEN**") {
            has_when = has_when || !value.trim().is_empty();
        } else if let Some(value) = text.trim().strip_prefix("**THEN**") {
            has_then = has_then || !value.trim().is_empty();
        }
    }
    if in_scenario && has_when && has_then {
        return Ok(());
    }

    if !found {
        return Err(format!(
            "review_risk='high' requires acceptance scenarios, but plan '{plan_id}' does not declare any; {guidance}"
        ));
    }
    Err(format!(
        "review_risk='high' requires acceptance scenarios, but plan '{plan_id}' has no observable bullet (a concrete, verifiable outcome of at least eight characters) or complete OpenSpec scenario; {guidance}"
    ))
}

impl TeamRuntime {
    /// The one production dispatch path: a task on a plan step (1-based),
    /// checked against the board before anything is provisioned. The lead's
    /// `team_dispatch` tool and the Control Room form both land here.
    // One parameter per dispatch knob — the tool and the Control Room form pass them explicitly.
    #[allow(clippy::too_many_arguments)]
    pub async fn dispatch_on_plan(
        &self,
        brief: String,
        model: Option<String>,
        reasoning_effort: Option<String>,
        worker_id: Option<String>,
        review_risk: Option<String>,
        read_back: bool,
        plan_id: &str,
        step: usize,
    ) -> Result<(WorkerRecord, bool), String> {
        let plan_id = plan_id.trim();
        if plan_id.is_empty() || step < 1 {
            return Err(
                "team_dispatch requires 'plan_id' (a board plan id) and 'step' (a 1-based integer). Create the plan first with plan_create."
                    .to_string(),
            );
        }
        let plan = PlanRef {
            plan_id: plan_id.to_string(),
            step: step - 1,
        };
        self.dispatch_request(DispatchRequest {
            brief,
            tier: None,
            dispatch_routing: true,
            source: DispatchSource::Ipc,
            sender: MessageSender::User,
            model,
            reasoning_effort,
            worker_id,
            plan: Some(plan),
            review_risk,
            read_back,
        })
        .await
    }

    /// Plan-free dispatch, kept for tests that exercise worker lifecycle only.
    #[cfg(test)]
    pub async fn dispatch(
        &self,
        brief: String,
        model: Option<String>,
    ) -> Result<WorkerRecord, String> {
        self.dispatch_with_id(brief, model, None, None).await
    }

    #[cfg(test)]
    pub async fn dispatch_with_id(
        &self,
        brief: String,
        model: Option<String>,
        worker_id: Option<String>,
        review_risk: Option<String>,
    ) -> Result<WorkerRecord, String> {
        self.dispatch_request(DispatchRequest {
            brief,
            tier: None,
            dispatch_routing: false,
            source: DispatchSource::Ipc,
            sender: MessageSender::User,
            model,
            reasoning_effort: None,
            worker_id,
            plan: None,
            review_risk,
            read_back: false,
        })
        .await
        .map(|(worker, _)| worker)
    }

    #[cfg(test)]
    pub async fn dispatch_task(
        &self,
        brief: String,
        model: Option<String>,
        reasoning_effort: Option<String>,
        worker_id: Option<String>,
    ) -> Result<WorkerRecord, String> {
        self.dispatch_request(DispatchRequest {
            brief,
            tier: None,
            dispatch_routing: false,
            source: DispatchSource::Ipc,
            sender: MessageSender::User,
            model,
            reasoning_effort,
            worker_id,
            plan: None,
            review_risk: None,
            read_back: false,
        })
        .await
        .map(|(worker, _)| worker)
    }

    /// The one dispatch entry point. The returned pair is the worker and the
    /// idempotent-reuse flag.
    pub(super) async fn dispatch_request(
        &self,
        request: DispatchRequest,
    ) -> Result<(WorkerRecord, bool), String> {
        self.dispatch_request_on(request, None).await
    }

    /// [`Self::dispatch_request`] with the lead's optional `host` pin: `None`
    /// lets placement choose, `Some("local")` keeps the worker here, and
    /// `Some(name)` names a paired host.
    pub(super) async fn dispatch_request_on(
        &self,
        request: DispatchRequest,
        host: Option<String>,
    ) -> Result<(WorkerRecord, bool), String> {
        let routed = self.prepare_dispatch_routing(&request).await?;
        let result = self.dispatch_locked(request, routed, host).await;
        if matches!(result, Ok((_, false))) {
            self.signal_board_changed();
        }
        result
    }

    async fn prepare_dispatch_routing(
        &self,
        request: &DispatchRequest,
    ) -> Result<Option<RoutedDispatch>, String> {
        if !request.dispatch_routing {
            return Ok(None);
        }
        if let Some(worker_id) = request.worker_id.as_deref() {
            let records = self.records.lock().await;
            if records.iter().any(|worker| worker.id == worker_id) {
                return Ok(None);
            }
        }
        let plan = request
            .plan
            .as_ref()
            .ok_or_else(|| "dispatch routing requires a board plan step".to_string())?;
        let board = self
            .board()
            .ok_or_else(|| "the plan board is not available".to_string())?;
        let step_text = board
            .get(&plan.plan_id)?
            .steps
            .get(plan.step)
            .ok_or_else(|| format!("plan {} has no step {}", plan.plan_id, plan.step + 1))?
            .text
            .clone();
        self.route_implementation_dispatch(request, &step_text, &request.brief)
            .await
            .map(Some)
    }

    async fn dispatch_locked(
        &self,
        request: DispatchRequest,
        routed: Option<RoutedDispatch>,
        host: Option<String>,
    ) -> Result<(WorkerRecord, bool), String> {
        // The gate the router applies to a Claude Code agent dispatch: an
        // external-lead dispatch by tier, with no explicit model. A reused
        // worker id skips routing, so the retry path needs it here.
        let agent_gate = request.sender == MessageSender::ExternalLead
            && request.source == DispatchSource::LeadTool
            && request.model.is_none()
            && self.external_lead_attached();
        let DispatchRequest {
            brief,
            tier,
            dispatch_routing,
            source: _,
            sender: _,
            model,
            reasoning_effort,
            worker_id,
            plan,
            review_risk,
            read_back,
        } = request;
        let _guard = self.merge_lock.lock().await;
        if brief.trim().is_empty() {
            return Err("the worker brief is empty".to_string());
        }
        // High-risk work needs observable acceptance scenarios on the
        // dispatched board plan, which the lead verifies at closing
        // integration; standard dispatch needs none.
        let review_risk = match review_risk.as_deref() {
            None | Some("standard") => "standard".to_string(),
            Some("high") => {
                let plan = plan.as_ref().ok_or_else(|| {
                    "review_risk='high' requires a board plan step: dispatch with plan_id and step on a plan that declares acceptance scenarios".to_string()
                })?;
                let doc = self.plan_document(&plan.plan_id)?;
                require_acceptance_scenarios(&plan.plan_id, &doc)?;
                "high".to_string()
            }
            Some(other) => {
                return Err(format!(
                    "review_risk must be 'standard' or 'high', not '{other}'"
                ));
            }
        };
        if let Some(id) = worker_id.as_deref() {
            validate_worker_id(id)?;
            let existing = {
                let records = self.records.lock().await;
                records.iter().find(|worker| worker.id == id).cloned()
            };
            if let Some(existing) = existing {
                let retry_model = if dispatch_routing {
                    match tier.as_deref() {
                        Some("auto") | None if model.is_none() => existing.model.clone(),
                        _ => self.lead_model_choice(
                            tier.as_deref().filter(|tier| *tier != "auto"),
                            model.clone(),
                        )?,
                    }
                } else {
                    model.clone()
                };
                let retry_effort = if dispatch_routing && reasoning_effort.is_none() {
                    existing.reasoning_effort.clone()
                } else {
                    reasoning_effort.clone()
                };
                if existing.brief != brief
                    || existing.model != retry_model
                    || existing.reasoning_effort != retry_effort
                    || existing.read_back != read_back
                    || plan.as_ref().is_some_and(|plan| {
                        existing.plan_id.as_deref() != Some(plan.plan_id.as_str())
                            || existing.plan_step != Some(plan.step)
                    })
                {
                    return Err(format!(
                        "worker '{id}' already exists with a different brief, model, reasoning effort, read_back, or plan step; use team_status instead of guessing a new ID (to move it to another model, use team_resume with `tier` or `model`)"
                    ));
                }
                if existing.branch != agent_branch(id) {
                    return Err(format!("worker '{id}' has an invalid branch identity"));
                }
                self.validate_model(&existing.model, &existing.reasoning_effort)?;
                if let Some(agent) = self
                    .agent_retry_target(&existing, routed.as_ref(), tier.as_deref(), agent_gate)
                    .await
                {
                    return Box::pin(self.retry_agent_worker(existing, agent, host.as_deref()))
                        .await
                        .map(|worker| (worker, true));
                }
                if !existing.brief_sent
                    && !self.live.lock().await.contains_key(id)
                    && matches!(
                        existing.status,
                        WorkerStatus::Dispatching
                            | WorkerStatus::Failed
                            | WorkerStatus::Interrupted
                    )
                {
                    // A re-dispatch starts a turn in the worker's checkout, so
                    // it is refused while a proof owns that checkout — checked
                    // under this dispatch's merge lock, like every other turn
                    // start (finding claimRace).
                    self.proving_guard(id)?;
                    if !existing.worktree.is_dir() {
                        return Err(format!("worker '{id}' has no recoverable worktree"));
                    }
                    // A handed-back worker's agent may still be writing in
                    // a dirty checkout: no Mnemo model starts there (plan
                    // ee73bd2f decision 3; a re-dispatch never keeps changes).
                    self.handed_back_takeover_refusal(&existing, false).await?;
                    let existing = self.refresh_before_redispatch(existing).await;
                    return Box::pin(self.start_worker(existing))
                        .await
                        .map(|worker| (worker, true));
                }
                return Ok((existing, true));
            }
        }
        // The plan board refuses before any record, branch, or worktree exists.
        let opening = match &plan {
            Some(plan) => {
                let board = self
                    .board()
                    .ok_or_else(|| "the plan board is not available".to_string())?;
                let header = board.brief_for(&plan.plan_id, plan.step + 1)?;
                // Steps of this plan with an open task, other than this one:
                // parallel work, which needs contracts for shared files.
                let in_flight = self.in_flight_steps(&plan.plan_id, plan.step).await;
                board.contract_gate(&plan.plan_id, plan.step, &in_flight)?;
                let blockers = board.dispatch_blockers(&plan.plan_id)?;
                if !blockers.is_empty() {
                    return Err(format!(
                        "plan {} cannot be dispatched until its OpenSpec artifacts are complete:\n\n{}",
                        plan.plan_id,
                        blockers.join("\n\n")
                    ));
                }
                Some(format!("{}\n---\n\n{brief}", header.trim_end()))
            }
            None => None,
        };
        let (model, reasoning_effort, tier, routing, routing_rows, claude_agent) = if dispatch_routing
        {
            let routed = routed.ok_or_else(|| "dispatch routing was not prepared".to_string())?;
            (
                routed.model,
                routed.reasoning_effort,
                routed.tier,
                routed.routing,
                routed.rows,
                routed.claude_agent,
            )
        } else {
            (model, reasoning_effort, tier, None, Vec::new(), None)
        };
        self.validate_model(&model, &reasoning_effort)?;
        if let Some(id) = worker_id.as_deref() {
            let branch = agent_branch(id);
            if self
                .records
                .lock()
                .await
                .iter()
                .any(|worker| worker.branch == branch)
            {
                return Err(format!(
                    "worker ID prefix collides with an existing {branch}"
                ));
            }
        }
        // Placement runs after the tier and model are settled: a remote worker
        // does not count against this computer's slots, so the local gate runs
        // only when the worker stays here (its message stays byte-identical).
        // Boxed: dispatch is already a deep future, and placement talks to
        // hosts.
        let placement = Box::pin(self.place_worker(PlacementRequest {
            pinned: host.as_deref(),
            claude_agent: claude_agent.is_some(),
        }))
        .await?;
        if matches!(placement, Placement::Local) {
            let active = self.active_workers_for_slots().await;
            let slots = self.persistence.slots.load(Ordering::SeqCst);
            if active >= slots {
                return Err(format!("all {slots} worker slots are busy"));
            }
        }
        if claude_agent.is_some() {
            // A worker placed on a host gets no WorktreeCreate launch, so only
            // the agent cap applies to it; a local start also refuses while a
            // local agent worker waits for its agent (see
            // [`TeamRuntime::agent_launch_refusal_for`]).
            let remote = matches!(placement, Placement::Node(_));
            if let Some(refusal) = self.agent_launch_refusal_for(None, remote).await {
                return Err(refusal);
            }
        }
        let placed = plan.as_ref().map(|plan| (plan.plan_id.clone(), plan.step));
        let provisioned = self
            .provision_worker(
                brief,
                opening,
                model,
                reasoning_effort,
                worker_id,
                review_risk,
                tier,
                plan,
            )
            .await;
        // Provisioning leaves the worker stopped; the read-back flag lands on
        // the stored record before its session starts, so the opening kickoff
        // matches the record the session was started from.
        let result = match provisioned {

            Ok(record) => {
                for mut row in routing_rows {
                    row.with_worker_id(&record.id);
                    self.append_dispatch_routing_row(&row);
                }
                let routing_for_record = routing.clone();
                // The opening prompt ends by naming the lead commit the
                // checkout starts from.
                let opening_prompt = self.opening_with_base(&record).await;
                let prompt_for_record = opening_prompt.clone();
                self.update_worker(&record.id, |worker| {
                    worker.read_back = read_back;
                    worker.routing = routing_for_record;
                    worker.opening_prompt = prompt_for_record;
                })
                .await;
                let mut record = WorkerRecord {
                    read_back,
                    routing,
                    opening_prompt,
                    ..record
                };
                if let Placement::Node(choice) = &placement {
                    // The worker keeps its local shadow checkout; a node
                    // checkout is prepared beside it and synced with bundles.
                    let base = record.base_commit.clone().unwrap_or_default();
                    // An agent worker's session is started on the node over SSH:
                    // the connection rides the record so `team_status` and the
                    // dispatch answer can name it.
                    let ssh = if claude_agent.is_some() {
                        choice.ssh.clone()
                    } else {
                        None
                    };
                    match Box::pin(self.prepare_remote_checkout(
                        &mut record,
                        choice,
                        &base,
                        false,
                        ssh,
                    ))
                    .await
                    {
                        Ok(()) => {}
                        Err(error) if choice.pinned => {
                            let text = format!(
                                "could not prepare a checkout on host '{}': {error}; worker '{}' keeps its local checkout; retry with the same worker ID",
                                choice.name, record.id
                            );
                            self.fail_worker(&record.id, text.clone()).await;
                            return Err(text);
                        }
                        Err(error) => {
                            eprintln!(
                                "team: could not place worker {} on host '{}' ({}): {error}; running it locally",
                                record.id, choice.name, choice.os
                            );
                            let active = self.active_workers_for_slots().await;
                            let slots = self.persistence.slots.load(Ordering::SeqCst);
                            if active >= slots {
                                let text = format!("all {slots} worker slots are busy");
                                self.fail_worker(&record.id, text.clone()).await;
                                return Err(text);
                            }
                            // The fallback starts the worker on this computer,
                            // so an agent worker must pass the waiting-worker
                            // check the local placement makes: two waiting agent
                            // workers would leave the one WorktreeCreate hook
                            // refusing every launch (audit finding on plan
                            // 5e64ccd5).
                            if claude_agent.is_some() {
                                if let Some(refusal) =
                                    self.agent_launch_refusal_for(None, false).await
                                {
                                    let text = format!(
                                        "{refusal}; {}",
                                        agent_refusal_retry_hint(&refusal)
                                    );
                                    self.fail_worker(&record.id, text.clone()).await;
                                    return Err(text);
                                }
                            }
                        }
                    }
                }
                if let Some(agent) = claude_agent {
                    Box::pin(self.start_agent_worker(record, agent)).await
                } else {
                    Box::pin(self.start_worker(record)).await
                }
            }
            Err(err) => Err(err),
        };
        if result.is_ok() {
            if let Some((plan_id, step)) = &placed {
                // Parallel work: the seams between the steps need a final
                // integration check before the plan can close. Best-effort;
                // the dispatch already succeeded.
                let in_flight = self.in_flight_steps(plan_id, *step).await;
                if !in_flight.is_empty() {
                    if let Some(board) = self.board() {
                        let mut parallel = in_flight;
                        parallel.push(*step);
                        if let Err(e) = board.ensure_integration_step(plan_id, &parallel) {
                            eprintln!("team: integration step for {plan_id} not added: {e}");
                        }
                    }
                }
            }
        }
        result.map(|worker| (worker, false))
    }

    /// Prepare `record`'s checkout on a worker node and store it on the record.
    ///
    /// The checkout is reserved before `prepare_checkout` because the record
    /// only names it once that call returned; the reconciler must not release
    /// the fresh `wt/agent-*` checkout in between. The reservation is dropped
    /// once the record is persisted, or as soon as preparation failed.
    ///
    /// `ssh` is the connection a Claude Code agent worker's session is started
    /// on; it lands on the record in the same write as the checkout, so a
    /// persisted remote record always names the connection its session needs.
    /// Every other caller passes `None`.
    pub(super) async fn prepare_remote_checkout(
        &self,
        record: &mut WorkerRecord,
        choice: &NodeChoice,
        base: &str,
        keep_reserved: bool,
        ssh: Option<String>,
    ) -> Result<(), String> {
        if base.trim().is_empty() {
            return Err("the worker has no base commit to send".to_string());
        }
        let node = self
            .remote
            .server()
            .ok_or_else(|| "worker hosts are not available in this window".to_string())?
            .node(&choice.node_id);
        self.remote.ensure_catalog(&node, &choice.name).await?;
        self.remote.reserve(&choice.node_id, &record.branch);
        let prepared = self
            .remote
            .prepare_checkout(&choice.node_id, &record.branch, base, false)
            .await;
        let mut remote = match prepared {
            Ok(remote) => remote,
            Err(error) => {
                self.remote.release_reservation(&choice.node_id, &record.branch);
                return Err(error);
            }
        };
        remote.ssh = ssh;
        self.update_worker(&record.id, |worker| {
            worker.remote = Some(remote.clone());
        })
        .await;
        if let Err(error) = self.persist().await {
            // The record must not name a checkout the saved state does not:
            // put it back and leave the node checkout to the reconciler.
            self.update_worker(&record.id, |worker| {
                worker.remote = None;
            })
            .await;
            self.remote
                .release_reservation(&choice.node_id, &record.branch);
            return Err(error);
        }
        record.remote = Some(remote);
        if !keep_reserved {
            self.remote
                .release_reservation(&choice.node_id, &record.branch);
        }
        Ok(())
    }

    /// The other steps (0-based) of `plan_id` with an open task: a worker not
    /// merged, cancelled, or stopped (the ledger's notion of closed).
    async fn in_flight_steps(&self, plan_id: &str, except_step: usize) -> Vec<usize> {
        let records = self.records.lock().await;
        let mut steps: Vec<usize> = records
            .iter()
            .filter(|w| w.plan_id.as_deref() == Some(plan_id) && !ledger::is_closed(w))
            .filter_map(|w| w.plan_step)
            .filter(|step| *step != except_step)
            .collect();
        steps.sort_unstable();
        steps.dedup();
        steps
    }

    /// The closing line of a worker's opening prompt: the lead commit its
    /// checkout starts from. `None` (logged) when git cannot name it; a
    /// dispatch never fails over it.
    pub(super) fn base_line<'a>(
        &'a self,
        worktree: &'a Path,
        sha: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let lead = match current_branch(&*self.git, &self.workspace_root).await {
                Ok(lead) => lead,
                Err(err) => {
                    eprintln!("team: base line skipped, no lead branch: {err}");
                    return None;
                }
            };
            let subject = match self.git.subject(worktree, sha).await {
                Ok(subject) => subject,
                Err(err) => {
                    eprintln!("team: base line skipped, no subject for {sha}: {err}");
                    return None;
                }
            };
            Some(format!(
                "You start at {} ({subject}), the tip of {lead} when you were dispatched.",
                short_sha(sha)
            ))
        })
    }

    /// Bring an idle implementation worker that has no commits of its own and
    /// a clean checkout up to the lead branch tip, when the lead moved on.
    /// Returns the new tip and its subject after a fast-forward and persists
    /// the new `base_commit`; `None` in every other case, including a git
    /// error, which leaves the worktree as it is and is logged. Never rebases
    /// or resets. The caller holds the merge lock.
    pub(super) fn refresh_worker_base<'a>(
        &'a self,
        worker_id: &'a str,
    ) -> BoxFuture<'a, Option<(String, String)>> {
        Box::pin(async move {
            let worker = self.worker(worker_id).await.ok()?;
            let base = worker.base_commit.clone()?;
            if worker.kind != "implementation"
                || worker.claude_agent.is_some()
                || worker.branch.is_empty()
                || matches!(
                    worker.status,
                    WorkerStatus::Merged | WorkerStatus::Merging | WorkerStatus::Cancelled
                )
            {
                return None;
            }
            let outcome: Result<Option<(String, String)>, String> = async {
                let lead = current_branch(&*self.git, &self.workspace_root).await?;
                if phase3::tip(&*self.git, &worker.worktree).await? != base {
                    return Ok(None);
                }
                let lead_tip = self
                    .git
                    .resolve(&self.workspace_root, &lead)
                    .await?
                    .ok_or_else(|| format!("git rev-parse {lead} failed: unknown revision"))?;
                if lead_tip == base {
                    return Ok(None);
                }
                let moved = fast_forward_checkout(
                    &*self.git,
                    self.workspace_root.clone(),
                    worker.worktree.clone(),
                    lead,
                )
                .await?;
                if !moved {
                    return Ok(None);
                }
                let tip = phase3::tip(&*self.git, &worker.worktree).await?;
                let subject = self.git.subject(&worker.worktree, &tip).await?;
                Ok(Some((tip, subject)))
            }
            .await;
            match outcome {
                Ok(Some((tip, subject))) => {
                    let stored = tip.clone();
                    self.update_worker(worker_id, |worker| worker.base_commit = Some(stored))
                        .await;
                    if let Err(err) = self.persist().await {
                        eprintln!("team: could not persist the fast-forwarded base of {worker_id}: {err}");
                    }
                    Some((tip, subject))
                }
                Ok(None) => None,
                Err(err) => {
                    eprintln!("team: base refresh of {worker_id} skipped: {err}");
                    None
                }
            }
        })
    }

    /// The Claude Code agent a re-dispatched step must run as, when its first
    /// dispatch failed before the agent started: no agent, no brief handed over,
    /// `Dispatching`, `Failed` or `Interrupted` (the statuses the restart path
    /// accepts), and no live session. `None` for every other reuse, which keeps
    /// the Mnemo restart path (audit finding on plan 5e64ccd5).
    async fn agent_retry_target(
        &self,
        existing: &WorkerRecord,
        routed: Option<&RoutedDispatch>,
        tier: Option<&str>,
        agent_gate: bool,
    ) -> Option<ClaudeAgentDispatch> {
        if existing.claude_agent.is_some()
            || existing.brief_sent
            || !matches!(
                existing.status,
                WorkerStatus::Dispatching | WorkerStatus::Failed | WorkerStatus::Interrupted
            )
            || self.live.lock().await.contains_key(&existing.id)
        {
            return None;
        }
        if let Some(agent) = routed.and_then(|routed| routed.claude_agent.clone()) {
            return Some(agent);
        }
        if !agent_gate {
            return None;
        }
        // A reused worker id skips routing: ask the tier the lead asked for, or
        // the one the record settled on.
        // "auto" asks for no tier in particular, like an absent one.
        let tier = tier
            .filter(|tier| *tier != "auto")
            .or(existing.tier.as_deref());
        self.claude_agent_rung(tier)
    }

    /// Take the agent path again for a re-dispatched step that never started:
    /// place the worker (honouring the lead's pin), prepare its checkout and
    /// hand the lead the session again. It never starts a Mnemo session.
    async fn retry_agent_worker(
        &self,
        existing: WorkerRecord,
        agent: ClaudeAgentDispatch,
        host: Option<&str>,
    ) -> Result<WorkerRecord, String> {
        let id = existing.id.clone();
        self.proving_guard(&id)?;
        if !existing.worktree.is_dir() {
            return Err(format!("worker '{id}' has no recoverable worktree"));
        }
        self.handed_back_takeover_refusal(&existing, false).await?;
        let mut existing = self.refresh_before_redispatch(existing).await;
        let placement = self
            .place_worker(PlacementRequest {
                pinned: host,
                claude_agent: true,
            })
            .await?;
        match &placement {
            Placement::Node(choice) => {
                // A worker on a host gets no WorktreeCreate launch, so only
                // the agent cap applies.
                if let Some(refusal) = self.agent_launch_refusal_for(None, true).await {
                    return Err(refusal);
                }
                let base = existing.base_commit.clone().unwrap_or_default();
                Box::pin(self.prepare_remote_checkout(
                    &mut existing,
                    choice,
                    &base,
                    false,
                    choice.ssh.clone(),
                ))
                .await?;
            }
            Placement::Local => {
                let active = self.active_workers_for_slots().await;
                let slots = self.persistence.slots.load(Ordering::SeqCst);
                if active >= slots {
                    return Err(format!("all {slots} worker slots are busy"));
                }
                if let Some(refusal) = self.agent_launch_refusal_for(None, false).await {
                    return Err(refusal);
                }
            }
        }
        Box::pin(self.start_agent_worker(existing, agent)).await
    }

    /// The re-dispatch half of the refresh guard: fast-forward a worker that
    /// never started, and swap the base line of its stored opening prompt for
    /// the new tip. Returns the record to start.
    fn refresh_before_redispatch(&self, existing: WorkerRecord) -> BoxFuture<'_, WorkerRecord> {
        Box::pin(async move {
            let Some((tip, _)) = self.refresh_worker_base(&existing.id).await else {
                return existing;
            };
            if let Some(line) = self.base_line(&existing.worktree, &tip).await {
                let prompt = with_base_line(
                    existing.opening_prompt.as_deref().unwrap_or(&existing.brief),
                    &line,
                );
                self.update_worker(&existing.id, |worker| worker.opening_prompt = Some(prompt))
                    .await;
                if let Err(err) = self.persist().await {
                    eprintln!("team: could not persist the new base line of {}: {err}", existing.id);
                }
            }
            self.worker(&existing.id).await.unwrap_or(existing)
        })
    }

    /// How far a worker's branch is behind the lead branch: the lead commits
    /// it lacks, which files of those the branch also changes, and the lead
    /// branch's name, so a report can name the `team_integrate` call that
    /// brings it up to date.
    ///
    /// `None` unless that is worth reporting: an implementation worker with a
    /// branch that is not Merged, Merging or Cancelled, more than 0 missing
    /// lead commits, and missing lead commits that change files outside the
    /// lead's own bookkeeping ([`phase3::is_lead_bookkeeping`]). A git error
    /// keeps the plain commit count (`lead_files` 0, no overlap), so a failing
    /// git call never hides a stale branch.
    pub(super) async fn stale_base(&self, worker: &WorkerRecord) -> Option<StaleBase> {
        if worker.kind != "implementation"
            || worker.branch.is_empty()
            || matches!(
                worker.status,
                WorkerStatus::Merged | WorkerStatus::Merging | WorkerStatus::Cancelled
            )
        {
            return None;
        }
        let lead = current_branch(&*self.git, &self.workspace_root).await.ok()?;
        let missing = match commits_missing(
            &*self.git,
            self.workspace_root.clone(),
            worker.branch.clone(),
            lead.clone(),
        )
        .await
        {
            Ok(0) => return None,
            Ok(missing) => missing,
            Err(err) => {
                eprintln!("team: stale base of {} not counted: {err}", worker.id);
                return None;
            }
        };
        let (lead_files, overlap) = self.stale_base_files(worker, &lead).await?;
        Some(StaleBase {
            missing,
            lead_branch: lead,
            lead_files,
            overlap,
        })
    }

    /// The files the lead commits since the branches split change, outside the
    /// lead's own bookkeeping, and the ones `worker`'s branch also changes:
    /// `None` when the lead changed only its own bookkeeping, and `(0, [])`
    /// when git cannot compare the branches (the plain stale-base report).
    async fn stale_base_files(
        &self,
        worker: &WorkerRecord,
        lead: &str,
    ) -> Option<(usize, Vec<String>)> {
        let undecided = |err: &str| {
            eprintln!("team: stale base of {} not compared: {err}", worker.id);
            Some((0, Vec::new()))
        };
        let base = match self
            .git
            .merge_base(&self.workspace_root, &worker.branch, lead)
            .await
        {
            Ok(Some(base)) => base,
            Ok(None) => return undecided("the branches share no history"),
            Err(err) => return undecided(&err.to_string()),
        };
        let lead_paths: Vec<String> = match self
            .git
            .diff_names(&self.workspace_root, &base, lead)
            .await
        {
            Ok(paths) => paths
                .into_iter()
                .filter(|path| !phase3::is_lead_bookkeeping(path))
                .collect(),
            Err(err) => return undecided(&err.to_string()),
        };
        if lead_paths.is_empty() {
            return None;
        }
        let worker_paths = match self
            .git
            .diff_names(&self.workspace_root, &base, &worker.branch)
            .await
        {
            Ok(paths) => paths,
            Err(err) => return undecided(&err.to_string()),
        };
        let mut overlap: Vec<String> = lead_paths
            .iter()
            .filter(|path| worker_paths.contains(*path))
            .cloned()
            .collect();
        overlap.sort();
        overlap.dedup();
        Some((lead_paths.len(), overlap))
    }

    /// The record's opening prompt ending with the base line, or the stored
    /// prompt unchanged when the record has no base or git cannot name it.
    fn opening_with_base<'a>(&'a self, record: &'a WorkerRecord) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let base = record.base_commit.as_deref()?;
            match self.base_line(&record.worktree, base).await {
                Some(line) => Some(with_base_line(
                    record.opening_prompt.as_deref().unwrap_or(&record.brief),
                    &line,
                )),
                None => record.opening_prompt.clone(),
            }
        })
    }

    /// The note a prompt to an idle implementation worker starts with when
    /// its checkout was just fast-forwarded to the lead tip. A steer, a busy
    /// session and every refusal give `None`; the git work runs outside the
    /// live lock.
    pub(super) fn fast_forward_note<'a>(
        &'a self,
        worker_id: &'a str,
        kind: Option<InboxKind>,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            if kind.unwrap_or(InboxKind::Prompt) != InboxKind::Prompt {
                return None;
            }
            let idle = match self.live.lock().await.get(worker_id) {
                Some(live) => !live.busy.load(Ordering::SeqCst),
                None => false,
            };
            if !idle {
                return None;
            }
            let (tip, subject) = self.refresh_worker_base(worker_id).await?;
            Some(format!(
                "[From Mnemo2] The lead branch moved: your checkout was fast-forwarded to {} ({subject}).",
                short_sha(&tip)
            ))
        })
    }

    /// Warnings a dispatch answer carries about the lead checkout: uncommitted
    /// `.coding/` files (outside the bookkeeping folders Mnemo serves from the
    /// lead's own store) that the worker's checkout will not contain.
    pub(super) fn lead_checkout_warnings(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async move {
            match phase3::uncommitted_lead_files(&*self.git, &self.workspace_root).await {
                Ok(files) if !files.is_empty() => {
                    let listed = files.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
                    let more = if files.len() > 5 { ", ..." } else { "" };
                    vec![format!(
                        "The lead checkout has {} uncommitted file(s) under .coding/ that this worker's checkout will not contain: {listed}{more}. Commit them first if the worker needs them.",
                        files.len()
                    )]
                }
                Ok(_) => Vec::new(),
                Err(err) => {
                    eprintln!("team: lead checkout warning skipped: {err}");
                    Vec::new()
                }
            }
        })
    }
}

/// The first 8 hex digits of a commit sha.
pub(super) fn short_sha(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

/// `prompt` ending in `line` as its own paragraph, replacing a base line the
/// prompt already ends with.
fn with_base_line(prompt: &str, line: &str) -> String {
    let trimmed = prompt.trim_end();
    let body = match trimmed.rfind('\n') {
        Some(at) if trimmed[at + 1..].starts_with("You start at ") => trimmed[..at].trim_end(),
        _ => trimmed,
    };
    format!("{body}\n\n{line}")
}

/// How far a worker's branch is behind the lead branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StaleBase {
    /// The lead-branch commits the worker's branch does not have.
    pub(super) missing: u64,
    /// The lead checkout's current branch.
    pub(super) lead_branch: String,
    /// How many files those missing lead commits change outside the lead's own
    /// bookkeeping; 0 when git could not compare the branches.
    pub(super) lead_files: usize,
    /// The files both the missing lead commits and the worker's branch change,
    /// sorted; empty when git could not compare them or none overlap.
    pub(super) overlap: Vec<String>,
}

/// The `team_integrate` call that brings `worker_id`'s branch up to date with
/// `lead_branch`, quoted in the stale-base report and its `hint`.
pub(super) fn integrate_call(worker_id: &str, lead_branch: &str) -> String {
    format!("team_integrate {{\"worker_id\":\"{worker_id}\",\"branch\":\"{lead_branch}\"}}")
}

/// The line `team_check` and `team_merge` append for a stale worker branch: the
/// lead files the branch also changes, or — when git could not compare the
/// branches — the plain commit count, naming the `team_integrate` call that
/// brings it up to date.
///
/// `None` when git compared the branches and none of the lead's files overlap
/// the worker's: the lead check after the merge covers that combination, so
/// only `team_status`'s count reports it.
pub(super) fn stale_base_line(stale: &StaleBase, worker_id: &str) -> Option<String> {
    let call = integrate_call(worker_id, &stale.lead_branch);
    if stale.overlap.is_empty() && stale.lead_files > 0 {
        return None;
    }
    if !stale.overlap.is_empty() {
        let listed = stale
            .overlap
            .iter()
            .take(5)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let more = if stale.overlap.len() > 5 { ", ..." } else { "" };
        return Some(format!(
            "stale base: the lead branch changed {} file(s) this branch also changes ({listed}{more}) since it branched; the checks ran without those changes. Run {call}; checks and review then start over.",
            stale.overlap.len()
        ));
    }
    Some(format!(
        "stale base: the lead branch has {} commit(s) this branch does not; the checks ran without them. If they matter, run {call}; checks and review then start over.",
        stale.missing
    ))
}

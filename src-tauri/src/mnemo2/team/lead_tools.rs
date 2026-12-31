// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The lead's host-tool surface: the tool specs a lead or worker session
//! is offered, the executor for lead tool calls, and the answer builders
//! (`team_status`, worker answers) they return.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mnemo::app::history_db::HistoryDb;
use mnemo::headless::{HostToolSpec, Transcript};
use mnemo::memory::transcript_index::{
    SyncReport, TranscriptHit, TranscriptIndex, TranscriptSource,
};
use mnemo::tool::{SafetyLevel, ToolResult};
use serde::Serialize;
use serde_json::{json, Value};

use crate::mnemo2::dispatch_routing::RoutingMode;
use crate::mnemo2::phase3::{self, ReviewEvidence};

use super::agent_watch;
use super::audit::{audit_agent_started_refusal, AuditDispatch};
use super::check_run::activity::BriefScope;
use super::claude_node::{ClaudeStatusAnswer, CLAUDE_STATUS};
use super::control::ResumeChoice;
use super::deletion::worker_checkout;
use super::findings_ledger;
use super::merge::QueuedCall;
use super::record::{
    session_name, with_launch_token, ChangeSource, MessageSender, RemoteCheckout, WorkerRecord,
    WorkerStatus,
};
use super::remote::{checks_hash, HostDirectory, Qualification};
use super::routing::tier_ids;
use super::dispatch::{
    BoxFuture, DispatchRequest, DispatchSource, PlanRef, StaleBase, dispatch_result, integrate_call,
    stale_base_line,
};
use super::TeamRuntime;

/// The worker tiers offered `session_search` (plan 5d3e19ac). The rollout
/// starts on the routine tier so the per-worker call count can show whether
/// the searches pay for themselves before the tool widens to other tiers.
pub(crate) const WORKER_SESSION_SEARCH_TIERS: &[&str] = &["routine"];

/// The most hits one lead `session_search` call returns.
pub(crate) const SESSION_SEARCH_LEAD_MAX_LIMIT: usize = 30;

/// The most hits one worker `session_search` call returns (plan 5d3e19ac).
pub(crate) const SESSION_SEARCH_WORKER_MAX_LIMIT: usize = 10;

/// The most workers one lead `team_delete` call removes at once.
pub(crate) const TEAM_DELETE_MAX: usize = 50;

/// The tier a worker's offered tools are chosen from: an audit worker never
/// gets `session_search`, whatever its tier (plan 5d3e19ac). Callers pass the
/// result to [`TeamRuntime::worker_host_tools_for_tier`], so an audit gets the
/// base tool set.
pub(super) fn worker_tool_tier<'a>(kind: &str, tier: Option<&'a str>) -> Option<&'a str> {
    if kind == "audit" {
        None
    } else {
        tier
    }
}

/// Whether the workers of one tier are offered `session_search`.
pub(super) fn tier_offers_session_search(tier: Option<&str>) -> bool {
    tier.is_some_and(|tier| WORKER_SESSION_SEARCH_TIERS.contains(&tier))
}

impl TeamRuntime {
    /// The lead's team delegation, review, and repair host tools.
    pub fn lead_host_tools(&self) -> Vec<HostToolSpec> {
        let guidance = self.tier_guidance();
        // With tiers configured the lead picks among the tiers' models only.
        let lead_models = if guidance.is_some() {
            self.tiered_models()
        } else {
            self.current_models()
        };
        let routing_mode = self
            .routing
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .mode;
        let model_description = if guidance.is_some() {
            "A specific model from the tiers, only when the tier's first model does not fit; it overrides `tier`. Prefer `tier`; models outside the tiers are refused."
        } else {
            "The exact endpoint/model spec this worker runs on. Choose it per task: a strong reasoning model for design-heavy, cross-cutting, or debugging work; a fast, inexpensive model for mechanical edits, boilerplate, or test scaffolding. Omit to use the configured default."
        };
        let mut model = json!({"type": "string", "description": model_description});
        let tier_description = match (&guidance, routing_mode) {
            (Some(text), RoutingMode::Auto) => format!(
                "Optional: choose the cheapest tier that fits the step (a step with a complete spec fits routine or trivial, even across files), or auto to use the tier similar finished steps needed (else the fallback tier); the worker runs on that tier's first available model; an empty tier folds down.\n{text}"
            ),
            (Some(text), _) => format!(
                "Required: choose the cheapest tier that fits the step (a step with a complete spec fits routine or trivial, even across files), or auto to use the tier similar finished steps needed (else the fallback tier); the worker runs on that tier's first available model; an empty tier folds down.\n{text}"
            ),
            (None, _) => "The model tier. No tiers are configured (Settings > Tiers), so omit it and the default model is used.".to_string(),
        };

        let ladder = self.tier_ladder();
        let mut tier_names = tier_ids(&ladder);
        tier_names.push("auto");
        let tier = json!({
            "type": "string",
            "enum": tier_names,
            "description": tier_description,
        });
        let audit_tier = json!({
            "type": "string",
            "enum": tier_ids(&self.tier_ladder()),
            "description": "The audit's ladder tier; defaults to high. Empty tiers fold down. Audits are never routed by the routing hint; an unreported audit may be switched with team_resume, a reported audit is locked.",
        });
        let specs: Vec<&str> = lead_models
            .iter()
            .map(|model| model.spec.as_str())
            .collect();
        if !specs.is_empty() {
            model["enum"] = json!(specs);
        }
        let mut efforts: Vec<&str> = Vec::new();
        for effort in lead_models
            .iter()
            .flat_map(|model| &model.reasoning_efforts)
        {
            if !efforts.contains(&effort.as_str()) {
                efforts.push(effort);
            }
        }
        let mut reasoning_effort = json!({
            "type": "string",
            "description": "The worker's reasoning effort, chosen with its model: higher for hard design or debugging, lower for mechanical work. Applies to the model `tier` or `model` picks; a value that model does not support is rejected with its allowed list. Omit to use the model's configured default."
        });
        if !efforts.is_empty() {
            reasoning_effort["enum"] = json!(efforts);
        }
        let mut dispatch_required = vec!["worker_id", "plan_id", "step", "brief"];
        if guidance.is_some() && routing_mode != RoutingMode::Auto {
            dispatch_required.push("tier");
        }
        vec![
            HostToolSpec {
                name: "team_dispatch".to_string(),
                description: "Delegate one implementation task through TeamManager to a full executor worker, under a step of a plan on the plan board (plan first: plan_create, then dispatch with its plan_id and 1-based step). The worker receives the plan and its step automatically, so your brief is only the task-specific instructions. A step is checked off when one of its tasks merges and none is still open. Workers run in their own worktree and branch with file_edit, file_write, shell, git, and tests, and have no token or cost budget: give them whole, self-contained implementation tasks (code, tests, verification, commit), never read-only, content-only, or 'send me the file text' briefs. Choose a stable unique worker_id of 8-64 ASCII letters/digits and keep it with the brief/model; after a timeout or uncertain host result retry with that same identity, never a guessed replacement. Mark shared contracts, persistence, concurrency, security, or large/cross-cutting work with review_risk='high'; high-risk dispatch requires that plan to declare observable acceptance scenarios (plan_create acceptance_scenarios or plan_update add_acceptance_scenarios). The JSON response returns the authoritative worker ID and status. Never use generic agent spawning, Git, files, or team.json to infer or mutate worker lifecycle.".to_string(),
                parameters: json!({"type":"object","properties":{"host":{"type":"string","description":"Optional. Where the worker runs: \"local\" for this computer, or the name of a paired host from team_hosts. Omit it to let Mnemo choose: a connected host with a free slot that passed the project's checks, otherwise this computer. Claude Code agent tiers run on a host only when it is linked to an SSH connection (team_hosts link); otherwise on this computer."},"worker_id":{"type":"string","minLength":8,"maxLength":64,"pattern":"^[A-Za-z0-9]+$"},"plan_id":{"type":"string","description":"The board plan this task belongs to (from plan_create or plan_list). Required."},"step":{"type":"integer","minimum":1,"description":"The 1-based step of that plan this task works on. Required; an unknown, closed, or abandoned plan, a missing step, or a step that is already done is refused."},"brief":{"type":"string","description":"Task-specific instructions only. The worker automatically receives the plan (title, goal, context, decisions, interfaces, acceptance scenarios, step list) and the full text of its step; do not repeat them."},"tier":tier.clone(),"model":model.clone(),"reasoning_effort":reasoning_effort.clone(),"review_risk":{"type":"string","enum":["standard","high"],"description":"Optional; omitted means standard. Pass high for shared contracts, persistence, concurrency, security, or large/cross-cutting work: the worker then cannot merge without a fresh independent audit, and the plan must declare observable acceptance scenarios."},"read_back":{"type":"boolean","description":"Optional. When true, the worker's first turn only reads its spec and the files it names, then messages the lead with numbered questions (ambiguities, contradictions with the code, open decisions) or exactly 'No questions.', and waits for the lead's reply before changing files. Use it for large or subtle specs."}},"required":dispatch_required}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(team_dispatch_timeout_ms()),
            },
            HostToolSpec {
                name: "team_audit_dispatch".to_string(),
                description: "Dispatch a fresh read-only independent audit of one implementation worker's current branch/tip for a high-risk review. The reviewer_id is a stable unique 8-64 ASCII letters/digits ID of your choosing; retry a timed-out dispatch with that same identity for the same worker and tip, and choose a new reviewer_id after any fix commit moves the tip. By default the new audit continues this worker's newest usable earlier audit: it carries only that audit's own report and the change since the tip it inspected, and the answer says \"continues audit <id>\" (or \"fresh audit (<reason>)\"); pass fresh: true for a blank audit. When that earlier audit ran as your Claude Code agent and this one would too, the answer carries a continue_agent block instead of claude_agent: SendMessage its message to the agent it names and do not launch a new agent; Mnemo finishes the new audit from that agent's next report. The audit receives the worker's board plan, its intent brief, and the target diff — never the worker's own summary or findings — and cannot edit files, commit, merge, spawn, ask the user, or tick plan steps. On a tier that runs as a Claude Code agent, while Claude Code leads and no model is passed, the answer carries a claude_agent block instead of a Mnemo session: launch it with the Agent tool using the block's subagent_type (the read-only mnemo:mnemo-audit agent), model, isolation and prompt unchanged; Mnemo finishes the audit when the agent ends and fails it if its checkout changed or its HEAD moved. When it completes, link it through team_review's evidence.independent_reviewer_id and write an audit_adjudication; never merge the audit worker itself.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"},"reviewer_id":{"type":"string","minLength":8,"maxLength":64,"pattern":"^[A-Za-z0-9]+$"},"tier":audit_tier,"model":{"type":"string"},"reasoning_effort":{"type":"string","enum":["max","high","medium","low","minimal","none"]},"brief":{"type":"string"},"fresh":{"type":"boolean","description":"Start a blank audit instead of continuing this worker's previous audit. Default false: a worker already audited at an earlier tip has that audit continued with only its own earlier report and the changes since."}},"required":["worker_id","reviewer_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_prove_regression".to_string(),
                description: "Prove a bug-fixing worker's regression test fails without its fix, in the worker's own checkout while it is idle. The outcome arrives as the check 'regression test fails without the fix', as the finding 'regression-not-red' when the test still passes without the fix, or as 'regression-proof-inconclusive' when the run could not decide, plus a notice. Refused unless the worker is idle and its plan is bug_fixing with a regression test. Returns at once; the proof runs in the background and team_message, team_resume, team_route_fix, review_fix and team_merge are refused for that worker until it finishes.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"}},"required":["worker_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_mutation_check".to_string(),
                description: "Run the project's mutation command over one worker's change diff and report every changed line that no test catches as a low-severity 'No test catches: ...' finding. Refused with 'configure [mutation] in .coding/checks.toml' when the project configured no mutation command, and refused while the worker is busy. Returns at once; the run is expensive (minutes to hours) and finishes with a notice.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"}},"required":["worker_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_run_checks".to_string(),
                description: "Run the .coding/checks.toml commands through the machine's heavy-command slots. With worker_id it runs the worker-scope commands (every command the [scope] table does not mark lead or on_request) in that worker's checkout at its current tip and records each result as a check on that tip. Without worker_id it is the lead check: it runs the worker-scope and lead-scope commands on a snapshot of the lead branch's tip, records no check on any worker, and records its pass on every open plan whose merges its tip holds; an implementation or bug_fixing plan that merged a non-Markdown change closes only after such a pass covers all its merges. A pass ticks a plan's lone Integration check step and tries to close every covered plan whose steps are all done. Mnemo also starts the lead check itself after the merge that leaves a plan waiting only on it. on_request adds the on_request commands (the real-git tier). Returns at once; a notice reports the results and names the commands left out by scope. Mnemo also starts a worker run on its own after a review with no open findings whose tip lacks passing checks. Use it instead of running the full checks yourself.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "worker_id":{"type":"string","description":"The worker whose checkout to check; omit it to check the lead branch."},
                    "on_request":{"type":"boolean","description":"Also run the commands .coding/checks.toml marks on_request (the real-git tier). Pass it only when the human asked for those checks; lead check only."}
                }}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "lead_run".to_string(),
                description: "Run one long command (a build, a full test run) in the lead checkout through Mnemo instead of the shell, so its live output shows in the Claude Code Mnemo output pane and the Checks view. Only exact commands listed in .coding/checks.toml `commands` or its `[lead_run] commands` table run; anything else is refused. It waits its turn on the machine's check line, at most one at a time, records nothing on any worker and ticks no plan step. Returns at once; a notice reports the exit result and the output's last lines. Never use it for a command that restarts Mnemo (npm run rebuild:mnemo2).".to_string(),
                parameters: json!({"type":"object","properties":{"command":{"type":"string","description":"The exact command, as listed in .coding/checks.toml commands or [lead_run] commands."}},"required":["command"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_message".to_string(),
                description: "Send a message to a worker; a busy worker receives it as a steer.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"},"text":{"type":"string"}},"required":["worker_id","text"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_status".to_string(),
                description: "Read authoritative TeamManager state for every worker or one exact returned worker_id. This is the only worker lifecycle/ID authority; never infer status from Git, worktrees, timestamps, or files. Pass plan_id to see one plan's workers. The answer is short: each worker is a short entry with what the lead acts on. `more` names the parts left out of it; call again with `include` and those names to get exactly those parts, in full (`opening_prompt` and `brief` can be included too). Pass detail true for the whole record. The answer also carries `lead`: whether Claude Code leads the team (kind external, attached true), idled out after a silent spell (attached false, idle_since_ms set), or the in-app lead leads (kind in_app). Ask when you need it; status is not pushed.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "worker_id":{"type":"string"},
                    "plan_id":{"type":"string","description":"Only the workers dispatched on this board plan."},
                    "detail":{"type":"boolean","description":"Return each worker's whole record instead of the short entry."},
                    "include":{"type":"array","items":{"type":"string","enum":STATUS_PARTS},"description":"Names in `more` (or opening_prompt, brief) to return in full beside the short entry; with detail, also return opening_prompt and brief."}
                }}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_stop".to_string(),
                description: "Cancel a worker's live session through TeamManager while retaining its record, branch, worktree, and commits. Use the exact ID returned by dispatch or team_status.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"}},"required":["worker_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_resume".to_string(),
                description: "Resume a stopped, interrupted, or failed worker (including an audit that has not reported) from its saved transcript through TeamManager. Returns the same worker ID with a new session generation. To move the worker to another model (it failed, or its model does not fit the work), pass `tier` or `model` (and optionally `reasoning_effort`): an idle worker is restarted on it with its transcript kept; a working one must be stopped first. The resumed worker is idle: send it a team_message to continue. A resume keeps the worker's runtime: onto a tier that runs as your Claude Code agent it resumes on that tier's Mnemo model unless you pass claude_agent: true to hand the step to your agent.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"},"tier":tier,"model":model,"reasoning_effort":reasoning_effort,"host":{"type":"string","description":"Optional. \"local\" continues a worker from another host on this computer, from its last synced commit. Omit it to continue the worker where it ran."},"claude_agent":{"type":"boolean","description":"Optional. While Claude Code leads, true hands the worker to your Claude Code agent on a tier that runs as one (answer: a claude_agent block). Default false: the worker stays a Mnemo worker on the tier's Mnemo model."}},"required":["worker_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_compact".to_string(),
                description: "Request real context compaction for a quiescent worker. A blocked or stopped session is detached and resumed once first. A returned working status means requested, not completed; use team_status and compaction events for the outcome.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"}},"required":["worker_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_review".to_string(),
                description: "Persist your review of the current worker tip and its complete finding list. Review more than the worker's summary: read the diff unanchored first, then record substantive evidence — intent, and, unless Mnemo2 finds the change light, also execution path, integration, test quality, and residual risk. Light means not high risk and either at most 60 changed lines, or only Markdown (.md) and test files changed; the answer says which rule applied. A passing test count alone is not a review. Send the full evidence in this first review of a tip: a second review only for a missing evidence field costs a round trip. Re-review after every fix. Example finding: {\"title\":\"main.js uses a default import\",\"detail\":\"game.js exports Game as a named export, so the page fails to load\",\"file\":\"src/main.js\",\"line\":1,\"severity\":\"high\"}.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "worker_id":{"type":"string"},
                    "summary":{"type":"string"},
                    "findings":{"type":"array","items":{
                        "type":"object",
                        "properties":{
                            "id":{"type":"string","description":"Stable id; derived from file+title when omitted. Reuse it when re-reviewing."},
                            "title":{"type":"string"},
                            "detail":{"type":"string","description":"Why it matters."},
                            "file":{"type":"string","description":"Repository-relative path."},
                            "line":{"type":"integer","minimum":0,"description":"1-based line; 0 or omitted for file-wide."},
                            "severity":{"type":"string","enum":crate::mnemo2::phase3::FINDING_SEVERITIES,"description":"Every open finding blocks the merge, whatever its severity."},
                            "status":{"type":"string","enum":crate::mnemo2::phase3::FINDING_STATUSES,"default":"open"},
                            "evidence":{"type":"string","description":"Required when status is fixed."},
                            "justification":{"type":"string","description":"Required when status is wontfix."},
                            "category":{"type":"string","description":"Optional kebab-case name for the kind of mistake, reused across reviews so Mnemo2 can count it (for example vacuous-test, missing-error-path, docs-out-of-sync). Reuse a category from the list in earlier team_review results when one fits."},
                            "enforce":{"type":"string","enum":["code","build","test","review"],"description":"Optional: where this kind of mistake could be stopped for good. code: a type or API that makes it impossible to write; build: a lint or policy test that fails the build; test: a test or check that catches it; review: only a person can judge it."}
                        },
                        "required":["title","detail","file","severity"]
                    }},
                    "evidence":{"type":"object","description":"Structured review evidence for the exact tip. A light change (test or documentation files only, or at most 60 changed lines) records only unanchored_pass and intent; every other change also requires execution, integration, test_quality, and residual_risk.","properties":{
                        "unanchored_pass":{"type":"boolean"},
                        "intent":{"type":"string"},
                        "execution":{"type":"string","description":"Required unless the change is light (test or documentation files only, or at most 60 changed lines)."},
                        "integration":{"type":"string","description":"Required unless the change is light (test or documentation files only, or at most 60 changed lines)."},
                        "test_quality":{"type":"string","description":"Required unless the change is light (test or documentation files only, or at most 60 changed lines)."},
                        "residual_risk":{"type":"string","description":"Required unless the change is light (test or documentation files only, or at most 60 changed lines)."},
                        "independent_reviewer_id":{"type":"string"},
                        "audit_adjudication":{"type":"string"}
                    },"required":["unanchored_pass","intent"]}
                },"required":["worker_id","summary","findings","evidence"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_check".to_string(),
                description: "Record a real completed check against the current worker tip; never record a command you did not run.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"},"name":{"type":"string"},"status":{"type":"string","enum":["passed","failed"]},"detail":{"type":"string"}},"required":["worker_id","name","status"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "review_fix".to_string(),
                description: "Apply one exact, tiny source replacement for an open finding, commit it on the worker branch, and invalidate review/checks.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"},"finding_id":{"type":"string"},"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"}},"required":["worker_id","finding_id","path","old_string","new_string"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(30_000),
            },
            HostToolSpec {
                name: "team_route_fix".to_string(),
                description: "Route a larger finding back to its tracked worker for repair and delta review. Pass `tier` to run this fix round on a ladder tier; `auto` (or no tier) keeps the worker's current tier. The prompt includes every open finding.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"},"finding_id":{"type":"string"},"tier":{"type":"string","enum":["auto","trivial","routine","medium","high","escalate"]}},"required":["worker_id","finding_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_resolve_finding".to_string(),
                description: "Close a finding with fixed evidence or a written wontfix justification.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"},"finding_id":{"type":"string"},"status":{"type":"string","enum":["fixed","wontfix"]},"evidence":{"type":"string"},"justification":{"type":"string"}},"required":["worker_id","finding_id","status"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_merge".to_string(),
                description: "Merge one reviewed worker only after exact-tip checks and findings close; never targets main and never pushes. While its check run or regression proof is still running the answer is `queued`: do not call it again or poll — Mnemo runs the same merge through every gate when that run ends and its result arrives as a notice. After a clean merge Mnemo2 closes the worker's session, releases its checkout (legacy folders are removed; pool folders stay detached for reuse) and deletes its branch (a safe delete: a branch that is not fully merged is kept), so never delete worker branches yourself; the merge commit keeps the worker's tip as its second parent.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"},"spec_impact_reason":{"type":"string","description":"Required only when the worker's plan declared no spec impact and its diff adds public types or fields, bumps a save-format version or adds keys to a configured data file: why that behaviour is not specified. Recorded as a plan decision (at least 20 characters)."}},"required":["worker_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(120_000),
            },
            HostToolSpec {
                name: "team_revert_merge".to_string(),
                description: "Revert a worker's earlier merge into the lead branch, only while that merge has not yet reached main.".to_string(),
                parameters: json!({"type":"object","properties":{"worker_id":{"type":"string"}},"required":["worker_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(120_000),
            },
            HostToolSpec {
                name: "team_agent_done".to_string(),
                description: "Report on a run of a worker that runs as a Claude Code agent. Mnemo finishes such a worker itself when its agent ends (the agent's last message becomes the report, and the usual finished notice follows), so call this only to mark the run failed (failed=true, with the reason as the report) or to replace the agent's last message with a fuller report. On a run Mnemo already finished it sends no second finished notice; failed=true then marks it Failed and sends the failed notice. Then team_check, team_review and team_merge work as for any worker.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "worker_id":{"type":"string","description":"The agent worker whose run you report on."},
                    "report":{"type":"string","description":"The agent's final report: the commit hash, the checks it ran and their results, and anything left open."},
                    "failed":{"type":"boolean","description":"True when the agent could not finish the step."}
                },"required":["worker_id","report"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_agent_started".to_string(),
                description: "Register the Claude Code agent you launched for an agent worker, right after launching it, so Mnemo follows its transcript: team_status then shows the agent's last activity, tool calls, tokens and whether it stalled or finished, and you get a notice when it goes silent for ten minutes or ends. Pass the agent's id; pass transcript_path when you know the agent's transcript file, otherwise Mnemo looks for ~/.claude/projects/*/*/subagents/agent-<agent_id>.jsonl (and keeps looking if it is not there yet). Only for a Working or Fixing agent worker; register again when you continue the step with a new agent. On a worker Mnemo handed back to its own models while you were away, and no Mnemo model has run on since, it restores the worker as an agent worker with your agent registered. For a worker on a host, agent_id is the session id start_session returned, transcript_path is ignored, and Mnemo follows the session's transcript on the host.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "worker_id":{"type":"string","description":"The agent worker the agent runs."},
                    "agent_id":{"type":"string","description":"The id of the Claude Code agent (the Agent tool's agent id)."},
                    "transcript_path":{"type":"string","description":"Optional: the agent's transcript file (agent-<agent_id>.jsonl)."}
                },"required":["worker_id","agent_id"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_progress".to_string(),
                description: "For a worker's Claude Code agent: post a one-line note after each milestone (code read, change in, tests pass, committed). The note goes into the worker's log and reaches the lead as a notice. Only for a Working or Fixing agent worker; the note is not empty and at most 500 characters.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "worker_id":{"type":"string","description":"The worker this agent runs (the worker_id in its prompt)."},
                    "note":{"type":"string","description":"One line, at most 500 characters."}
                },"required":["worker_id","note"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_integrate".to_string(),
                description: "Bring a worker up to date: when team_status, team_check or team_merge reports stale_base and the missing lead commits matter, call this with the lead branch. Merge an existing local branch into a worker's branch, in the worker's checkout, done by TeamManager: use it when a step needs another branch's work, or to bring a stale worker up to the lead branch. A conflict aborts the merge, changes nothing and lists the conflicting files. Refused while the worker is busy or its checkout is dirty.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "worker_id":{"type":"string","description":"The worker whose branch receives the merge."},
                    "branch":{"type":"string","description":"An existing local branch to merge in, for example the lead branch or another worker's wt/agent-* branch."}
                },"required":["worker_id","branch"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(120_000),
            },
            HostToolSpec {
                name: "team_tiers".to_string(),
                description: "The live tier setup: each tier's models in order with their health (available, unavailable until a time after a usage limit, or not configured), its effort, whether it runs as a Claude Code agent when Claude Code leads, and the tier and model a dispatch would run on now. Read it before choosing a tier or model, and whenever a result says the tiers changed.".to_string(),
                parameters: json!({"type":"object","properties":{}}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "team_quality".to_string(),
                description: "Whether merged work holds up, per tier and per model: merges, first-pass share, average fix rounds and findings, high findings, reverts, merges a later bug-fix plan changed the same files for, and cost per merge. Read-only; use it when deciding a tier or model on evidence rather than on impressions.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "window_days":{"type":"integer","description":"Days back from now to count merges over (default 30)."}
                }}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(30_000),
            },
            HostToolSpec {
                name: "session_search".to_string(),
                description: "Search what actually happened in past worker and lead conversations: the ground truth behind a memory record, a plan or a merge. Use memory_search first for decisions and root causes; use this to check a claim or see what was tried. With query it returns matching messages; with worker and seq and no query it returns that one message.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "query":{"type":"string","description":"Words to find in past messages. Optional when worker and seq name one message."},
                    "worker":{"type":"string","description":"A worker id, or 'lead', to narrow the search or to read one message from that transcript."},
                    "seq":{"type":"integer","description":"The message's zero-based index in the transcript, with worker and no query."},
                    "limit":{"type":"integer","description":"Maximum matches (1-30, default 10)."}
                }}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(60_000),
            },
            HostToolSpec {
                name: "history_query".to_string(),
                description: "Read-only SQL over Mnemo's own history in this project: llm_requests (every model call, from the trace index), routing_events (dispatch routing and outcomes), findings (review findings), workers and checks (the live team ledger), plans (the board) and backlog. Every table has a raw JSON column for json_extract. Call it without sql first to see the columns. At most 200 rows, 5 s.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "sql":{"type":"string","description":"One read-only SELECT or WITH statement over the history tables. Omit it to list the tables, their columns and sample rows."}
                }}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(15_000),
            },
            HostToolSpec {
                name: "team_hosts".to_string(),
                description: "Manage worker hosts: other Windows or Mac computers that run Mnemo workers for this project. list: each paired host with its OS, connection, free slots and whether it passed the project's checks. pair: a one-time code (valid for 10 minutes) and the two commands to run on the new host. revoke: remove a host by name or id; its running workers fail and can be resumed. link: tie a host to the SSH connection the lead starts Claude Code sessions on; linking is the user's approval for the lead to start Claude workers there, and unlink withdraws it. Mnemo places workers on hosts by itself; to choose one, pass host to team_dispatch.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "action":{"type":"string","enum":["list","pair","revoke","link","unlink"]},
                    "name":{"type":"string","description":"pair: the new host's name (default: its computer name). revoke, link, unlink: the host's name or id."},
                    "ssh":{"type":"string","description":"link: the name of the saved SSH connection (as the desktop app's list_start_targets shows it) that reaches this host as the same user the node runs as."}
                },"required":["action"]}),
                safety: SafetyLevel::NeedsApproval,
                timeout_ms: Some(30_000),
            },
            HostToolSpec {
                name: "team_delete".to_string(),
                description: "Delete workers you no longer need: their record, checkout and branch. Call with preview true first. Unmerged or uncommitted work is refused unless discard_work is true; a worker with a merge in progress or a running proof is always refused. Never delete worker branches or checkouts with git yourself.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "worker_ids":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":50,"description":"The workers to delete."},
                    "preview":{"type":"boolean","description":"Report what deleting each worker would remove and change nothing; call this first."},
                    "discard_work":{"type":"boolean","description":"Delete even when the worker has unmerged commits or uncommitted changes: that work is lost."}
                },"required":["worker_ids"]}),
                safety: SafetyLevel::NeedsApproval,
                timeout_ms: Some(120_000),
            },
        ]
    }

    /// `team_hosts`: list, pair, revoke, link, or unlink the paired worker hosts.
    async fn team_hosts(
        &self,
        action: &str,
        name: Option<&str>,
        ssh: Option<&str>,
    ) -> ToolResult {
        match self.hosts_action(action, name, ssh).await {
            Ok(value) => {
                ToolResult::success(serde_json::to_string_pretty(&value).unwrap_or_default())
            }
            Err(error) => ToolResult::error(error),
        }
    }

    /// The one implementation behind the `team_hosts` tool and the app's
    /// worker-host commands: run `action` and return its JSON object, or the
    /// error text.
    pub async fn hosts_action(
        &self,
        action: &str,
        name: Option<&str>,
        ssh: Option<&str>,
    ) -> Result<Value, String> {
        let Some(hosts) = self
            .hosts
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
        else {
            return Err("worker hosts are not available in this window".to_string());
        };
        match action {
            "list" => self.team_hosts_list(&hosts).await,
            "pair" => self.team_hosts_pair(&hosts, name).await,
            "revoke" => self.team_hosts_revoke(&hosts, name).await,
            "link" => self.team_hosts_link(name, ssh),
            "unlink" => self.team_hosts_unlink(name),
            _ => Err(
                "team_hosts requires 'action' to be list, pair, revoke, link, or unlink"
                    .to_string(),
            ),
        }
    }

    /// Set or clear the SSH connection on a paired host's record.
    fn set_host_ssh(
        &self,
        name: &str,
        ssh: Option<&str>,
    ) -> Result<mnemo::remote::pairing::NodeRecord, String> {
        let record = self.remote.host(name)?;
        let server = self
            .remote
            .server()
            .ok_or_else(|| "worker hosts are not available in this window".to_string())?;
        server.nodes().set_ssh(&record.node_id, ssh)
    }

    /// `team_hosts link`: tie a host to the saved SSH connection the lead
    /// starts Claude Code sessions on.
    fn team_hosts_link(&self, name: Option<&str>, ssh: Option<&str>) -> Result<Value, String> {
        let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
            return Err("team_hosts link requires 'name' (the host's name or id)".to_string());
        };
        if !valid_host_name(name) {
            return Err(HOST_NAME_REFUSAL.to_string());
        }
        let Some(ssh) = ssh
            .map(str::trim)
            .filter(|ssh| (1..=100).contains(&ssh.chars().count()))
            .filter(|ssh| !ssh.chars().any(char::is_control))
        else {
            return Err(
                "team_hosts link requires 'ssh': the SSH connection's name (1-100 characters)"
                    .to_string(),
            );
        };
        match self.set_host_ssh(name, Some(ssh)) {
            Ok(record) => Ok(json!({
                    "action": "team_hosts",
                    "linked": {"name": record.name, "node_id": record.node_id, "ssh": record.ssh},
                })),
            Err(error) => Err(format!("could not link host '{name}': {error}")),
        }
    }

    /// `team_hosts unlink`: drop a host's SSH connection.
    fn team_hosts_unlink(&self, name: Option<&str>) -> Result<Value, String> {
        let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
            return Err("team_hosts unlink requires 'name' (the host's name or id)".to_string());
        };
        if !valid_host_name(name) {
            return Err(HOST_NAME_REFUSAL.to_string());
        }
        match self.set_host_ssh(name, None) {
            Ok(record) => Ok(json!({
                    "action": "team_hosts",
                    "unlinked": {"name": record.name, "node_id": record.node_id, "ssh": record.ssh},
                })),
            Err(error) => Err(format!("could not unlink host '{name}': {error}")),
        }
    }

    /// `team_hosts list`: every paired host with its OS, connection, slots, and
    /// whether it passed this project's checks.
    ///
    /// `slots`, `busy`, and `catalog_ready` need a live status call, so they
    /// are `null` while the host is disconnected.
    async fn team_hosts_list(&self, hosts: &Arc<dyn HostDirectory>) -> Result<Value, String> {
        let Some(server) = hosts.server() else {
            return Ok(json!({
                    "action": "team_hosts",
                    "hub": {"listening": false, "address": null},
                    "hosts": [],
                }));
        };
        let commands = super::check_run::worker_scope_commands(&self.workspace_root);
        let checks = checks_hash(commands.as_slice());
        let states = self.remote.host_states();
        let mut listed = Vec::new();
        for record in server.nodes().list().unwrap_or_default() {
            let connected = server.is_connected(&record.node_id);
            let checks_state = match states.get(&record.node_id) {
                None => "pending".to_string(),
                Some(state) if state.checks_hash != checks => "pending".to_string(),
                Some(state) => match state.qualification {
                    Qualification::Passed => "passed".to_string(),
                    Qualification::Failed => format!(
                        "failed: {}",
                        state
                            .reason
                            .clone()
                            .unwrap_or_else(|| "the checks did not run".to_string())
                    ),
                    Qualification::Pending => "pending".to_string(),
                },
            };
            let mut entry = json!({
                "name": record.name,
                "node_id": record.node_id,
                "os": record.os,
                "connected": connected,
                "slots": Value::Null,
                "busy": Value::Null,
                "catalog_ready": Value::Null,
                "checks": checks_state,
                "last_seen_ms": record.last_seen_ms,
                "ssh": record.ssh,
                "claude_home": Value::Null,
            });
            if connected {
                if let Ok(status) = server.node(&record.node_id).status().await {
                    entry["slots"] = status.get("slots").cloned().unwrap_or(Value::Null);
                    let revision = server.catalog_revision();
                    entry["catalog_ready"] = json!(
                        status.get("catalog_revision").and_then(Value::as_str)
                            == Some(revision.as_str())
                    );
                }
                entry["busy"] = json!(self.remote.busy_on(&record.node_id).await);
                // Whether the node has a Claude Code config folder: shown so the
                // lead can tell the user to sign in there, and never a gate
                // (plan 5e64ccd5 decision D2).
                let remote = RemoteCheckout {
                    node_id: record.node_id.clone(),
                    node_name: record.name.clone(),
                    ..Default::default()
                };
                if let Ok(answer) = self
                    .remote
                    .call_node(&remote, CLAUDE_STATUS, json!({}), Duration::from_secs(30))
                    .await
                {
                    if let Ok(answer) = serde_json::from_value::<ClaudeStatusAnswer>(answer) {
                        entry["claude_home"] = json!(answer.exists);
                    }
                }
            }
            listed.push(entry);
        }
        Ok(json!({
                "action": "team_hosts",
                "hub": {"listening": true, "address": hosts.address()},
                "hosts": listed,
            }))
    }

    /// `team_hosts pair`: a one-time code and the two commands to run on the
    /// new host.
    async fn team_hosts_pair(
        &self,
        hosts: &Arc<dyn HostDirectory>,
        name: Option<&str>,
    ) -> Result<Value, String> {
        let name = name.map(str::trim).filter(|name| !name.is_empty());
        if let Some(name) = name {
            if !valid_host_name(name) {
                return Err(HOST_NAME_REFUSAL.to_string());
            }
        }
        let offer = match hosts.pair(name).await {
            Ok(offer) => offer,
            Err(error) => {
                return Err(format!("could not offer a pairing code: {error}"))
            }
        };
        let port = offer
            .hub
            .rsplit_once(':')
            .map(|(_, port)| port.to_string())
            .unwrap_or_else(|| offer.hub.clone());
        let name_flag = name
            .map(|name| format!(" --name {name}"))
            .unwrap_or_default();
        let expires_in_s = offer
            .expires_ms
            .saturating_sub(u64::try_from(phase3::now_ms()).unwrap_or(u64::MAX))
            / 1000;
        Ok(json!({
                "action": "team_hosts",
                "code": offer.code,
                "expires_in_s": expires_in_s,
                "hub": {"listening": true, "address": offer.hub},
                "commands": [
                    format!(
                        "mnemo2-node pair --hub {} --code {}{name_flag}",
                        offer.hub, offer.code
                    ),
                    "mnemo2-node run --workspace <an empty folder for Mnemo's work>".to_string(),
                ],
                "note": format!(
                    "Run both commands on the new host. This computer now accepts host connections on port {port}; allow it if a firewall prompt appears."
                ),
            }))
    }

    /// `team_hosts revoke`: drop a host and fail its running workers with the
    /// resumable text `team_resume` understands.
    async fn team_hosts_revoke(
        &self,
        hosts: &Arc<dyn HostDirectory>,
        name: Option<&str>,
    ) -> Result<Value, String> {
        let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
            return Err("team_hosts revoke requires 'name' (the host's name or id)".to_string());
        };
        if !valid_host_name(name) {
            return Err(HOST_NAME_REFUSAL.to_string());
        }
        let record = match hosts.revoke(name).await {
            Ok(record) => record,
            Err(error) => {
                return Err(format!("could not revoke host '{name}': {error}"))
            }
        };
        let failed_workers = self.fail_revoked_host(&record.node_id, &record.name).await;
        Ok(json!({
                "action": "team_hosts",
                "revoked": {"name": record.name, "node_id": record.node_id},
                "failed_workers": failed_workers,
            }))
    }

    /// The worker's host tools: report back to the lead, and re-read the plan.
    pub fn worker_host_tools(&self) -> Vec<HostToolSpec> {
        vec![
            HostToolSpec {
                name: "message_parent".to_string(),
                description: "Send a short status or question to the lead.".to_string(),
                parameters: json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
            HostToolSpec {
                name: "plan_read".to_string(),
                description: "Re-read your plan as it stands now, including decisions and interfaces the lead added after you started: call it with no arguments. Pass `capability` only to read one OpenSpec capability's current spec (the folder names under .coding/openspec/specs, e.g. tier-ladder).".to_string(),
                parameters: json!({"type":"object","properties":{"capability":{"type":"string","description":"Only to read an OpenSpec capability's spec instead of your plan; omit it to read your plan."}}}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(10_000),
            },
        ]
    }

    /// The worker's host tools for its tier (plan 5d3e19ac): the base set from
    /// [`Self::worker_host_tools`], plus `session_search` on the tiers in
    /// [`WORKER_SESSION_SEARCH_TIERS`]. Pass the result of [`worker_tool_tier`]
    /// so an audit worker gets the base set whatever its tier.
    pub fn worker_host_tools_for_tier(&self, tier: Option<&str>) -> Vec<HostToolSpec> {
        let mut tools = self.worker_host_tools();
        if tier_offers_session_search(tier) {
            tools.push(HostToolSpec {
                name: "session_search".to_string(),
                description: "Search past worker and lead conversations in this project: how an earlier step hit and solved the same error, test failure or file quirk. Use it when you are stuck or before a risky change, not for every step; your plan and the code come first. With query it returns matching messages; with worker and seq and no query it returns that one message.".to_string(),
                parameters: json!({"type":"object","properties":{
                    "query":{"type":"string","description":"Words to find in past messages. Optional when worker and seq name one message."},
                    "worker":{"type":"string","description":"A worker id, or 'lead', to narrow the search or to read one message from that transcript."},
                    "seq":{"type":"integer","description":"The message's zero-based index in the transcript, with worker and no query."},
                    "limit":{"type":"integer","description":"Maximum matches (1-10, default 5)."}
                }}),
                safety: SafetyLevel::AutoRun,
                timeout_ms: Some(60_000),
            });
        }
        tools
    }

    /// `team_delete`: remove workers the lead no longer needs — their record,
    /// checkout and branch — through the same deletion Mnemo2's delete dialog
    /// runs (plan 9d256baa step 4). With `preview` true it changes nothing.
    async fn team_delete(&self, args: Value) -> ToolResult {
        let Some(raw) = args.get("worker_ids").and_then(Value::as_array) else {
            return ToolResult::error("team_delete requires a 'worker_ids' array of worker ids");
        };
        let ids: Vec<String> = raw
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect();
        if ids.len() != raw.len() {
            return ToolResult::error(
                "team_delete: every 'worker_ids' entry must be a non-empty worker id string",
            );
        }
        if ids.is_empty() {
            return ToolResult::error("team_delete: name at least one worker to delete");
        }
        if ids.len() > TEAM_DELETE_MAX {
            return ToolResult::error(format!(
                "team_delete: {} workers at once is more than the {TEAM_DELETE_MAX} allowed; split the batch",
                ids.len()
            ));
        }
        let preview = args
            .get("preview")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let discard_work = args
            .get("discard_work")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // An id with no worker fails the whole deletion batch, so it is
        // reported on its own and only the workers that exist are deleted.
        let mut lines: Vec<Option<String>> = vec![None; ids.len()];
        let mut known: Vec<(usize, WorkerRecord)> = Vec::new();
        let mut failed = 0_usize;
        for (index, id) in ids.iter().enumerate() {
            match self.worker(id).await {
                Ok(record) => known.push((index, record)),
                Err(_) => {
                    lines[index] = Some(format!("{id}: no worker {id}"));
                    failed += 1;
                }
            }
        }
        let batch: Vec<String> = known
            .iter()
            .map(|(_, record)| record.id.clone())
            .collect();
        let mut rows: Vec<Value> = Vec::new();
        if preview {
            let checked = if batch.is_empty() {
                Vec::new()
            } else {
                match self.deletion_preview(&batch).await {
                    Ok(checked) => checked,
                    Err(error) => return ToolResult::error(error),
                }
            };
            for ((index, record), deletion) in known.iter().zip(checked.iter()) {
                let checkout = match worker_checkout(&self.workspace_root, record) {
                    Some(kind) if deletion.checkout => kind.path().display().to_string(),
                    _ => "none".to_string(),
                };
                let branch = if deletion.branch.is_empty() {
                    "none".to_string()
                } else {
                    deletion.branch.clone()
                };
                let outcome = if let Some(reason) = &deletion.blocked {
                    format!("cannot be deleted: {reason}")
                } else if deletion.discards_work() {
                    "would discard work".to_string()
                } else {
                    "can be deleted".to_string()
                };
                lines[*index] = Some(format!(
                    "{}: branch {branch}, checkout {checkout}, {} unmerged commit(s), uncommitted work {} — {outcome}",
                    deletion.worker_id,
                    deletion.unmerged_commits,
                    if deletion.uncommitted { "yes" } else { "no" },
                ));
                rows.push(json!({
                    "worker_id": deletion.worker_id,
                    "branch": deletion.branch,
                    "checkout": checkout,
                    "unmerged_commits": deletion.unmerged_commits,
                    "uncommitted": deletion.uncommitted,
                    "blocked": deletion.blocked,
                    "can_be_deleted": deletion.blocked.is_none(),
                }));
            }
        } else if !batch.is_empty() {
            let outcome = match self.delete_workers(&batch, discard_work).await {
                Ok(outcome) => outcome,
                Err(error) => return ToolResult::error(error),
            };
            for ((index, _), result) in known.iter().zip(outcome.results.iter()) {
                match &result.error {
                    None => lines[*index] = Some(format!("deleted {}", result.worker_id)),
                    Some(error) => {
                        lines[*index] = Some(format!("{}: {error}", result.worker_id));
                        failed += 1;
                    }
                }
            }
            rows = outcome
                .results
                .iter()
                .map(|result| {
                    json!({
                        "worker_id": result.worker_id,
                        "name": result.name,
                        "error": result.error,
                    })
                })
                .collect();
        }
        let text = lines.into_iter().flatten().collect::<Vec<_>>().join("\n");
        let data = json!(rows);
        if failed == 0 {
            ToolResult::success(text).with_data(data)
        } else {
            ToolResult::error(text).with_data(data)
        }
    }

    /// Execute a built-in lead host-tool call.
    pub async fn handle_lead_host_tool(&self, name: &str, args: Value) -> ToolResult {
        // Boxed: the future of the whole tool table is large, and callers
        // (the in-app lead, tests) hold it on their own stack.
        Box::pin(self.handle_lead_host_tool_from(name, args, MessageSender::Lead)).await
    }

    /// Execute a lead host-tool call with its caller's identity attached.
    ///
    /// Boxed so every caller — tests with several calls included — holds only
    /// a pointer and not the whole tool table on its stack.
    pub async fn handle_lead_host_tool_from(
        &self,
        name: &str,
        args: Value,
        sender: MessageSender,
    ) -> ToolResult {
        Box::pin(self.lead_host_tool_body(name, args, sender)).await
    }

    /// The lead host-tool table itself, boxed by
    /// [`Self::handle_lead_host_tool_from`] so that a caller's stack holds a
    /// pointer instead of this whole body.
    async fn lead_host_tool_body(
        &self,
        name: &str,
        args: Value,
        sender: MessageSender,
    ) -> ToolResult {
        if name == "team_dispatch" {
            let (Some(brief), Some(worker_id)) = (
                args.get("brief").and_then(Value::as_str),
                args.get("worker_id").and_then(Value::as_str),
            ) else {
                return ToolResult::error(
                    "team_dispatch requires 'brief' and a caller-chosen stable 'worker_id'",
                );
            };
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string);
            let review_risk = args
                .get("review_risk")
                .and_then(Value::as_str)
                .map(str::to_string);
            let read_back = args
                .get("read_back")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let tier = args.get("tier").and_then(Value::as_str).map(str::to_string);
            let reasoning_effort = args
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .map(str::to_string);
            let plan_id = args
                .get("plan_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let step = args
                .get("step")
                .and_then(Value::as_u64)
                .and_then(|step| usize::try_from(step).ok())
                .unwrap_or(0);
            if plan_id.is_empty() || step < 1 {
                return ToolResult::error(
                    "team_dispatch requires 'plan_id' (a board plan id) and 'step' (a 1-based integer). Create the plan first with plan_create.",
                );
            }
            let mode = self
                .routing
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .mode;
            let explicit_model = model.is_some();
            // Read before the dispatch.
            let mut warnings = self.lead_checkout_warnings().await;
            if sender == MessageSender::ExternalLead {
                if let Some(line) = self.tier_changes().changed_line() {
                    warnings.push(line);
                }
                if let Some(line) = model
                    .as_deref()
                    .and_then(|model| self.bypass_warning(tier.as_deref(), model))
                {
                    warnings.push(line);
                }
            }
            let host = args
                .get("host")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(str::to_string);
            let result = self
                .dispatch_request_on(
                    DispatchRequest {
                        brief: brief.to_string(),
                        tier,
                        dispatch_routing: true,
                        source: DispatchSource::LeadTool,
                        sender,
                        model,
                        reasoning_effort,
                        worker_id: Some(worker_id.to_string()),
                        plan: Some(PlanRef {
                            plan_id: plan_id.to_string(),
                            step: step - 1,
                        }),
                        review_risk,
                        read_back,
                    },
                    host,
                )
                .await;
            // A worker on a host whose link was withdrawn since it was placed
            // (a reused or retried dispatch) gets no session block.
            let mut result = result;
            let unlinked = result
                .as_mut()
                .ok()
                .and_then(|(worker, _)| self.withhold_unlinked_session(worker));
            let mut answer = dispatch_result(
                result,
                "team_dispatch",
                mode,
                Some(&self.workspace_root),
                explicit_model,
                warnings,
            );
            if let Some(text) = unlinked {
                answer.output = format!("{}\n{text}", answer.output);
            }
            return answer;
        }
        if name == "team_audit_dispatch" {
            let Some(worker_id) = args.get("worker_id").and_then(Value::as_str) else {
                return ToolResult::error("team_audit_dispatch requires a 'worker_id' string");
            };
            let Some(reviewer_id) = args.get("reviewer_id").and_then(Value::as_str) else {
                return ToolResult::error("team_audit_dispatch requires a 'reviewer_id' string");
            };
            let requested_tier = args.get("tier").and_then(Value::as_str).unwrap_or("high");
            let model = args.get("model").and_then(Value::as_str).map(str::to_string);
            let explicit_model = model.is_some();
            let reasoning_effort = args
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .map(str::to_string);
            let brief = args
                .get("brief")
                .and_then(Value::as_str)
                .map(str::to_string);
            // Continuing this worker's earlier audit is the default (plan
            // cda8cd3c); `fresh` asks for a blank audit instead.
            let fresh = args.get("fresh").and_then(Value::as_bool).unwrap_or(false);
            // From the attached external lead, a tier that runs as a Claude
            // Code agent audits as the lead's read-only agent: the answer's
            // claude_agent block carries it (plan c0387e12).
            let result = Box::pin(self.audit_dispatch_from(AuditDispatch {
                worker_id,
                reviewer_id,
                tier: Some(requested_tier),
                model,
                reasoning_effort,
                brief,
                fresh,
                sender,
            }))
            .await;
            let (result, continuation) = match result {
                Ok(outcome) => (
                    Ok((outcome.record, outcome.reused)),
                    Some(outcome.continuation.line()),
                ),
                Err(error) => (Err(error), None),
            };
            // A follow-up whose earlier audit's agent is continued: the lead
            // messages that agent instead of launching one (plan cda8cd3c).
            if let (Ok((record, reused)), Some(continuation)) = (&result, &continuation) {
                if continues_audit_agent(record) {
                    return continue_audit_agent_answer(
                        &self.workspace_root,
                        record,
                        *reused,
                        continuation,
                    );
                }
            }
            let mut answer = dispatch_result(
                result,
                "team_audit_dispatch",
                RoutingMode::Off,
                Some(&self.workspace_root),
                explicit_model,
                Vec::new(),
            );
            // The lead must know which it got: a blank audit, or a follow-up
            // that carries the earlier audit's own report and the delta. It
            // rides inside the JSON receipt, whose shape the lead parses.
            if let Some(continuation) = continuation {
                let mut receipt: Value =
                    serde_json::from_str(&answer.output).unwrap_or_else(|_| json!({}));
                if let Some(result) = receipt.get_mut("result").and_then(Value::as_object_mut) {
                    result.insert("continuation".to_string(), Value::String(continuation.clone()));
                }
                answer.output = receipt.to_string();
                if let Some(payload) = answer.data.as_mut().and_then(Value::as_object_mut) {
                    payload.insert("continuation".to_string(), Value::String(continuation));
                }
            }
            return answer;
        }
        if name == "team_prove_regression" || name == "team_mutation_check" {
            let Some(worker_id) = args.get("worker_id").and_then(Value::as_str) else {
                return ToolResult::error(format!("{name} requires a 'worker_id' string"));
            };
            let result = if name == "team_prove_regression" {
                self.prove_regression_tool(worker_id).await
            } else {
                self.mutation_check_tool(worker_id).await
            };
            return match result {
                Ok(text) => ToolResult::success(text),
                Err(error) => ToolResult::error(error),
            };
        }
        if name == "team_run_checks" {
            let worker_id = args.get("worker_id").and_then(Value::as_str);
            let on_request = args.get("on_request").and_then(Value::as_bool).unwrap_or(false);
            return match self.run_checks_with(worker_id, on_request).await {
                Ok(text) => ToolResult::success(text),
                Err(error) => ToolResult::error(error),
            };
        }
        if name == "lead_run" {
            let Some(command) = args.get("command").and_then(Value::as_str) else {
                return ToolResult::error("lead_run requires a 'command' string");
            };
            return match self.lead_run_tool(command).await {
                Ok(text) => ToolResult::success(text),
                Err(error) => ToolResult::error(error),
            };
        }
        if name == "team_agent_started" || name == "team_progress" {
            let Some(worker_id) = args.get("worker_id").and_then(Value::as_str) else {
                return ToolResult::error(format!("{name} requires a 'worker_id' string"));
            };
            if name == "team_progress" {
                let Some(note) = args.get("note").and_then(Value::as_str) else {
                    return team_tool_error("team_progress requires a 'note' string".to_string());
                };
                return match Box::pin(self.agent_progress(worker_id, note)).await {
                    Ok(worker) => ToolResult::success(format!("Posted the note for {worker_id}."))
                        .with_data(serde_json::to_value(&worker).unwrap_or(Value::Null)),
                    Err(error) => team_tool_error(error),
                };
            }
            let Some(agent_id) = args.get("agent_id").and_then(Value::as_str) else {
                return team_tool_error("team_agent_started requires an 'agent_id' string".to_string());
            };
            let transcript = args.get("transcript_path").and_then(Value::as_str);
            // An audit's agent registers itself when Mnemo hands it the
            // audit's checkout at launch (plan c0387e12); nothing else may
            // register one, so this is a refusal, not a failure.
            if self.is_audit_worker(worker_id).await {
                return ToolResult::success(audit_agent_started_refusal(worker_id));
            }
            return match Box::pin(self.agent_started(worker_id, agent_id, transcript)).await {
                Ok((worker, text)) => ToolResult::success(text)
                    .with_data(serde_json::to_value(&worker).unwrap_or(Value::Null)),
                Err(error) => team_tool_error(error),
            };
        }
        if name == "team_integrate" {
            let (Some(worker_id), Some(branch)) = (
                args.get("worker_id").and_then(Value::as_str),
                args.get("branch").and_then(Value::as_str),
            ) else {
                return ToolResult::error("team_integrate requires 'worker_id' and 'branch' strings");
            };
            return match self.integrate(worker_id, branch).await {
                Ok((worker, agent_note)) => {
                    let mut answer = worker_answer(&worker, "team_integrate");
                    if let Some(merged) = worker.integrations.last() {
                        answer.output = format!(
                            "{}\nMerged {} into {worker_id} at {}; its checks and review start over on the new tip.",
                            answer.output,
                            merged.branch,
                            super::dispatch::short_sha(&merged.commit)
                        );
                    }
                    if let Some(note) = agent_note {
                        answer.output = format!(
                            "{}\nPass this to its Claude Code agent with your next message: {note}",
                            answer.output
                        );
                    }
                    answer
                }
                Err(error) => team_tool_error(error),
            };
        }
        if name == "team_tiers" {
            if sender == MessageSender::ExternalLead {
                self.tier_changes().mark_seen();
            }
            let view = self.tiers_view();
            let output = serde_json::to_string(&json!({"action": "team_tiers", "result": view}))
                .unwrap_or_else(|_| "team_tiers".to_string());
            return ToolResult::success(output).with_data(view);
        }
        if name == "team_quality" {
            let window_days = args
                .get("window_days")
                .and_then(Value::as_u64)
                .and_then(|days| u32::try_from(days).ok())
                .unwrap_or(crate::mnemo2::quality::DEFAULT_WINDOW_DAYS);
            return match crate::mnemo2::quality::report(
                self.workspace_root.clone(),
                window_days,
            )
            .await
            {
                Ok(report) => {
                    let text = crate::mnemo2::quality::summary(&report);
                    let data = serde_json::to_value(&report).unwrap_or(Value::Null);
                    ToolResult::success(text.clone()).with_data(json!({
                        "summary": text,
                        "report": data,
                    }))
                }
                Err(error) => ToolResult::error(error),
            };
        }
        if name == "team_hosts" {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let host_name = args.get("name").and_then(Value::as_str);
            let ssh = args.get("ssh").and_then(Value::as_str);
            return Box::pin(self.team_hosts(action, host_name, ssh)).await;
        }
        if name == "team_status" {
            let plan_id = args
                .get("plan_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let in_plan = |worker: &WorkerRecord| {
                plan_id.is_none_or(|id| worker.plan_id.as_deref() == Some(id))
            };
            let worker_id = args.get("worker_id").and_then(Value::as_str);
            let result = match worker_id {
                Some(id) => self
                    .worker(id)
                    .await
                    .map(|worker| vec![worker].into_iter().filter(|w| in_plan(w)).collect()),
                None => Ok(self
                    .snapshot()
                    .await
                    .workers
                    .into_iter()
                    .filter(|w| in_plan(w))
                    .collect::<Vec<_>>()),
            };
            // The short entry is the default because the answer lands in the
            // lead's own context; `detail` asks for the whole record and
            // `include` brings back named parts in full.
            let detail = args.get("detail").and_then(Value::as_bool).unwrap_or(false);
            let include = status_include(&args);
            let (result, answer_workers) = match result {
                Ok(workers) => {
                    let ids: Vec<String> = workers.iter().map(|worker| worker.id.clone()).collect();
                    (Ok(self.status_views(&workers, detail).await), ids)
                }
                Err(err) => (Err(err), Vec::new()),
            };
            let check_activity = if include.iter().any(|name| name == "check_runs") {
                self.check_runs.activity.compact()
            } else {
                let scope = match worker_id {
                    Some(id) => BriefScope::Worker(id),
                    None if plan_id.is_some() => BriefScope::Plan(&answer_workers),
                    None => BriefScope::All,
                };
                self.check_runs.activity.brief(scope)
            };
            let has_runs = self.check_runs.activity.has_run();
            return team_status_result(
                result,
                self.lead_status(),
                detail,
                check_activity,
                self.spec_hygiene_line().await,
                &include,
                has_runs,
            );
        }
        if name == "session_search" {
            return self.session_search(args).await;
        }
        if name == "history_query" {
            return self.history_query(args).await;
        }
        if name == "team_delete" {
            return Box::pin(self.team_delete(args)).await;
        }
        let Some(worker_id) = args.get("worker_id").and_then(Value::as_str) else {
            return ToolResult::error(format!("{name} requires a 'worker_id' string"));
        };
        // The stale base is read before a merge, which would add the merge
        // commit to what the branch lacks.
        let stale = if matches!(name, "team_check" | "team_merge") {
            self.stale_base_of(worker_id).await
        } else {
            None
        };
        // A team_merge or team_route_fix that would be refused only because
        // the worker's regression proof or check run is still running waits
        // for it (plan 55ffe93e step 4). Either call replaces what was queued
        // for the worker before.
        let queueable = matches!(name, "team_merge" | "team_route_fix");
        let replaced = if queueable {
            self.queued_calls.remove(worker_id).map(|call| call.tool())
        } else {
            None
        };
        if queueable {
            let early = match Box::pin(self.queue_lead_call(name, worker_id, &args)).await {
                Ok(None) => None,
                Ok(Some(mut output)) => {
                    if let Some(line) = stale
                        .as_ref()
                        .and_then(|stale| stale_base_line(stale, worker_id))
                    {
                        output = format!("{output}\n{line}");
                    }
                    Some(ToolResult::success(output))
                }
                Err(err) => Some(worker_result(Err(err), name)),
            };
            if let Some(mut answer) = early {
                if let Some(tool) = replaced {
                    answer.output = format!("{}\n{}", answer.output, replaced_line(tool, worker_id));
                }
                return answer;
            }
        }
        // A team_resume that handed the step to the lead's Claude Code agent
        // (plan e52e0be1 decision 5) answers with the block to launch.
        let mut handoff_block: Option<Value> = None;
        // The same for a worker on a host: the `claude_session` block the
        // lead starts its session with over SSH (plan 5e64ccd5).
        let mut session_block: Option<Value> = None;
        // What a stop did to the worker's check run (plan f8088ffd step 25).
        let mut check_run_line: Option<&str> = None;
        let result = match name {
            "team_message" => match args.get("text").and_then(Value::as_str) {
                Some(text) => self.message(worker_id, text.to_string(), sender).await,
                None => Err("team_message requires a 'text' string".to_string()),
            },
            "team_stop" => self.stop_dropping_checks(worker_id).await.map(|(record, dropped)| {
                check_run_line = dropped.map(|dropped| dropped.stop_line());
                record
            }),
            "team_agent_done" => {
                let report = args.get("report").and_then(Value::as_str);
                let failed = args.get("failed").and_then(Value::as_bool).unwrap_or(false);
                match report {
                    Some(report) if !report.trim().is_empty() => {
                        self.agent_done(worker_id, report.to_string(), failed)
                            .await
                    }
                    _ => Err("team_agent_done requires a non-empty 'report' string".to_string()),
                }
            }
            "team_resume" => {
                match Box::pin(self.team_resume_tool(worker_id, &args, sender)).await {
                    Ok(resumed) => {
                        handoff_block = resumed.claude_agent;
                        session_block = resumed.claude_session;
                        Ok(resumed.worker)
                    }
                    Err(error) => Err(error),
                }
            }
            "team_compact" => self.compact(worker_id).await,
            "team_review" => {
                let summary = args.get("summary").and_then(Value::as_str).unwrap_or("");
                let evidence = args
                    .get("evidence")
                    .cloned()
                    .ok_or_else(|| {
                        "team_review requires a complete 'evidence' object with unanchored_pass and intent; execution, integration, test_quality, and residual_risk are also required unless the change is light (test or documentation files only, or at most 60 changed lines)"
                            .to_string()
                    })
                    .and_then(|value| {
                        serde_json::from_value::<ReviewEvidence>(value)
                            .map_err(|err| format!("invalid review evidence: {err}"))
                    });
                let findings = phase3::parse_findings(
                    &args.get("findings").cloned().unwrap_or_else(|| json!([])),
                );
                match (evidence, findings) {
                    (Ok(evidence), Ok(findings)) => {
                        // Boxed: the review (with its finished-session
                        // pruning) is large, and inlining it into this tool
                        // dispatch overflowed a debug test thread's stack.
                        Box::pin(self.review(worker_id, summary.to_string(), findings, evidence))
                            .await
                    }
                    (Ok(_), Err(err)) => Err(format!("invalid findings: {err}")),
                    (Err(err), _) => Err(err),
                }
            }
            "team_check" => {
                self.record_check(
                    worker_id,
                    args.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    args.get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    args.get("detail")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                )
                .await
            }
            "review_fix" => {
                self.review_fix(
                    worker_id,
                    args.get("finding_id").and_then(Value::as_str).unwrap_or(""),
                    args.get("path").and_then(Value::as_str).unwrap_or(""),
                    args.get("old_string").and_then(Value::as_str).unwrap_or(""),
                    args.get("new_string").and_then(Value::as_str).unwrap_or(""),
                )
                .await
            }
            "team_route_fix" => {
                self.route_fix_with_tier(
                    worker_id,
                    args.get("finding_id").and_then(Value::as_str).unwrap_or(""),
                    args.get("tier").and_then(Value::as_str),
                )
                .await
            }
            "team_resolve_finding" => {
                self.resolve_finding(
                    worker_id,
                    args.get("finding_id").and_then(Value::as_str).unwrap_or(""),
                    args.get("status").and_then(Value::as_str).unwrap_or(""),
                    args.get("evidence")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    args.get("justification")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                )
                .await
            }
            // The lead's own turn is parked on this call, so its busy flag
            // does not mean it is editing the branch.
            "team_merge" => {
                let reason = args.get("spec_impact_reason").and_then(Value::as_str);
                Box::pin(self.merge_with_reason(worker_id, true, reason)).await
            }
            "team_revert_merge" => self.revert_merge_as(worker_id, true).await,
            _ => Err(format!("unknown team host tool '{name}'")),
        };
        let reviewed = result.as_ref().ok().cloned();
        let mut answer = match (result, handoff_block, session_block) {
            (Ok(worker), Some(block), _) => agent_handoff_answer(&worker, block),
            (Ok(worker), None, Some(block)) => session_handoff_answer(&worker, block),
            (Ok(worker), None, None)
                if worker.claude_agent.is_some()
                    && matches!(name, "team_message" | "team_route_fix") =>
            {
                self.agent_continue_answer(worker, name).await
            }
            (result, _, _) => worker_result(result, name),
        };
        if let Some(tool) = replaced {
            answer.output = format!("{}\n{}", answer.output, replaced_line(tool, worker_id));
        }
        if let (true, Some(stale)) = (answer.success, stale) {
            if let Some(line) = stale_base_line(&stale, worker_id) {
                answer.output = format!("{}\n{line}", answer.output);
            }
        }
        if let (true, Some(line)) = (answer.success, check_run_line) {
            answer.output = format!("{}\n{line}", answer.output);
        }
        // Resume and route-fix results carry no `warnings` array: the tier
        // change line follows the JSON, as the stale-base line does.
        if answer.success
            && sender == MessageSender::ExternalLead
            && matches!(name, "team_resume" | "team_route_fix")
        {
            if let Some(line) = self.tier_changes().changed_line() {
                answer.output = format!("{}\n{line}", answer.output);
            }
        }
        if name == "team_review" && answer.success {
            if let Some(line) = finding_categories_line(&self.workspace_root) {
                answer.output = format!("{}\n{line}", answer.output);
            }
            // A category that keeps coming back is one line in the answer, so
            // the lead reads "this is now a proposal" instead of reviewing it
            // for the fourth time.
            if let Some(reviewed) = &reviewed {
                if let Some(line) = self.start_missing_checks(reviewed).await {
                    answer.output = format!("{}\n{line}", answer.output);
                }
                let lines =
                    findings_ledger::recurrence_lines(&self.workspace_root, &reviewed.findings);
                for line in lines {
                    answer.output.push('\n');
                    answer.output.push_str(&line);
                }
            }
        }
        answer
    }

    /// The `team_message` or `team_route_fix` answer for a worker that runs
    /// as a Claude Code agent, with the launch token a new agent needs.
    async fn agent_continue_answer(&self, worker: WorkerRecord, name: &str) -> ToolResult {
        // The answer names the SSH connection the worker's host is
        // linked to now, never the one its record stored: a relink
        // since placement is the user's approval to start the session
        // there. A host whose link was withdrawn gets no connection in
        // the block, plus the line that says so. The stored record is
        // unchanged (plan e8cb5112, step 2).
        let mut answer_worker = worker;
        let unlinked = self.withhold_unlinked_session(&mut answer_worker);
        // No registered agent: the lead launches a new one with this
        // message, which carries a fresh one-time launch token. A
        // session on a host never gets one.
        let token = if answer_worker.claude_agent_id.is_none() && answer_worker.remote.is_none() {
            self.issue_launch_token(&answer_worker.id).await.ok()
        } else {
            None
        };
        let mut answer = continue_agent_answer(&answer_worker, name, token.as_deref());
        if let Some(line) = unlinked {
            answer.output = format!("{}\n{line}", answer.output);
        }
        answer
    }

    /// Queue a `team_merge` or `team_route_fix` that waits only for the
    /// worker's running regression proof or check run: the answer to give at
    /// once, `None` when the call runs now (nothing runs, or this runtime
    /// cannot follow a queued call), or the refusal the call gets anyway.
    async fn queue_lead_call(
        &self,
        name: &str,
        worker_id: &str,
        args: &Value,
    ) -> Result<Option<String>, String> {
        // Without its own handle the runtime cannot run the call later: the
        // call then runs (and refuses) as it always did.
        if self.usage_limits.team().is_none() {
            return Ok(None);
        }
        let (call, wait, tip) = if name == "team_merge" {
            let reason = args.get("spec_impact_reason").and_then(Value::as_str);
            let Some((wait, tip)) = self.merge_wait(worker_id, true, reason).await? else {
                return Ok(None);
            };
            let call = QueuedCall::Merge {
                spec_impact_reason: reason.map(str::to_string),
                by_lead: true,
            };
            (call, wait, tip)
        } else {
            let finding_id = args.get("finding_id").and_then(Value::as_str).unwrap_or("");
            let tier = args.get("tier").and_then(Value::as_str);
            let Some((wait, tip)) = self.route_fix_wait(worker_id, finding_id, tier).await? else {
                return Ok(None);
            };
            let call = QueuedCall::RouteFix {
                finding_id: finding_id.to_string(),
                tier: tier.map(str::to_string),
            };
            (call, wait, tip)
        };
        Ok(self.queue_call(worker_id, call, tip, wait))
    }

    /// The text a queued call's notice carries when it ran: the answer the
    /// lead's own call would have given.
    pub(super) async fn queued_call_output(&self, call: &QueuedCall, worker: WorkerRecord) -> String {
        let name = call.tool();
        if worker.claude_agent.is_some() && name == "team_route_fix" {
            return self.agent_continue_answer(worker, name).await.output;
        }
        worker_answer(&worker, name).output
    }

    /// Point a dispatch answer's copy of an agent worker on a host at the SSH
    /// connection its host is linked to now: a host linked to another
    /// connection since placement names that one; a host whose link is gone
    /// gets its copy's connection cleared, so the answer carries no
    /// `claude_session` block, and the line that says so is returned. The
    /// stored record is unchanged.
    fn withhold_unlinked_session(&self, worker: &mut WorkerRecord) -> Option<String> {
        worker.claude_agent.as_ref()?;
        let remote = worker.remote.as_mut()?;
        remote.ssh.as_ref()?;
        match self.live_ssh_link(&remote.node_id) {
            Some(live) => {
                remote.ssh = Some(live);
                None
            }
            None => {
                remote.ssh = None;
                Some(super::control::unlinked_session_text(&remote.node_name))
            }
        }
    }

    /// `team_resume`: resume the worker where it ran, on another tier, or —
    /// with `host: "local"` — here. An agent worker on a host moves here
    /// unchanged, to be launched as the lead's own agent (plan 5e64ccd5).
    /// Kept out of the tool dispatcher, whose future is already deep.
    async fn team_resume_tool(
        &self,
        worker_id: &str,
        args: &Value,
        sender: MessageSender,
    ) -> Result<super::control::TierResume, String> {
        let tier = args.get("tier").and_then(Value::as_str).map(str::to_string);
        let model = args.get("model").and_then(Value::as_str).map(str::to_string);
        let reasoning_effort = args
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .map(str::to_string);
        // Only the external lead may let a Mnemo model take over a
        // handed-back worker's dirty checkout (plan ee73bd2f decision 3); the
        // in-app lead's tool has no such switch.
        let keep_changes = sender == MessageSender::ExternalLead
            && args
                .get("keep_changes")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let host = args
            .get("host")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|host| !host.is_empty());
        // Opt-in only (user decision 2026-12-06): a plain resume keeps the
        // worker's runtime, even onto a tier that runs as a Claude Code agent.
        let claude_agent = args
            .get("claude_agent")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let remote_agent = host == Some("local")
            && self.worker(worker_id).await.is_ok_and(|worker| {
                worker.remote.is_some() && agent_watch::runs_as_agent(&worker)
            });
        if remote_agent {
            if tier.is_some() || model.is_some() || reasoning_effort.is_some() {
                return Err("team_resume with host \"local\" moves the worker here unchanged; resume it here first, then change its tier.".to_string());
            }
            return Box::pin(self.relocate_agent_local(worker_id)).await;
        }
        if tier.is_none() && model.is_none() && reasoning_effort.is_none() {
            if claude_agent {
                return Err("claude_agent: true needs a tier.".to_string());
            }
            let worker = Box::pin(self.resume_keeping_on(worker_id, keep_changes, host)).await?;
            return Ok(super::control::TierResume {
                worker,
                claude_agent: None,
                claude_session: None,
            });
        }
        Box::pin(self.resume_on_tier(
            worker_id,
            ChangeSource::Lead,
            ResumeChoice {
                tier: tier.as_deref(),
                model,
                reasoning_effort,
                keep_changes,
                host,
                agent: claude_agent,
            },
        ))
        .await
    }

    /// The status views `team_status` answers: each worker's whole record and
    /// its compact entry, each with its derived `agent`, `cost_micros`,
    /// `agent_phase`, `stale_base` and `stale_overlap` (and the compact
    /// entry's `hint`) already added.
    fn status_views<'a>(
        &'a self,
        workers: &'a [WorkerRecord],
        detail: bool,
    ) -> BoxFuture<'a, Vec<StatusView>> {
        Box::pin(async move {
            let mut views = Vec::with_capacity(workers.len());
            for worker in workers {
                // A Completed agent worker whose agent writes again is moved
                // back to work before it is reported (plan e9cc916d).
                let resumed = if self.resume_agent_run_if_active(&worker.id).await {
                    self.worker(&worker.id).await.ok()
                } else {
                    None
                };
                let worker = resumed.as_ref().unwrap_or(worker);
                let agent = self.agent_view(worker).await;
                let agent_view = agent.as_ref().map(|agent| {
                    // The record was read before this look priced it.
                    let total = match (worker.cost_micros, agent.cost.micros) {
                        (None, None) => None,
                        (session, agent) => {
                            Some(session.unwrap_or(0).saturating_add(agent.unwrap_or(0)))
                        }
                    };
                    (agent.to_json(), total)
                });
                let phase = agent_watch::agent_phase(worker, agent.as_ref());
                let stale = self.stale_base(worker).await;
                let mut full = status_record_view(worker, detail);
                let mut compact = worker_status_view(worker, false);
                for view in [&mut full, &mut compact] {
                    let Some(object) = view.as_object_mut() else {
                        continue;
                    };
                    if let Some((agent_view, total)) = &agent_view {
                        // `waiting_on_background` rides in the agent object.
                        object.insert("agent".to_string(), agent_view.clone());
                        object.insert("cost_micros".to_string(), json!(total));
                    }
                    // Derived, never stored: the record has no such field.
                    if let Some(phase) = &phase {
                        object.insert("agent_phase".to_string(), json!(phase));
                    }
                    if let Some(stale) = &stale {
                        object.insert("stale_base".to_string(), json!(stale.missing));
                        // The files the lead also changed ride next to the
                        // count, so the lead sees what may break without a line.
                        if !stale.overlap.is_empty() {
                            object.insert("stale_overlap".to_string(), json!(stale.overlap));
                        }
                    }
                }
                // The hint rides where the lead looks, and only where a
                // stale-base line is due — overlapping files, or a git error
                // (never in `detail`, which is the whole record).
                if let (Some(stale), Some(object)) = (&stale, compact.as_object_mut()) {
                    if !detail && stale_base_line(stale, &worker.id).is_some() {
                        object.insert(
                            "hint".to_string(),
                            json!(integrate_call(&worker.id, &stale.lead_branch)),
                        );
                    }
                }
                views.push(StatusView { full, compact });
            }
            views
        })
    }

    /// The stale base of one worker, `None` when unknown or not worth reporting.
    fn stale_base_of<'a>(&'a self, worker_id: &'a str) -> BoxFuture<'a, Option<StaleBase>> {
        Box::pin(async move {
            let worker = self.worker(worker_id).await.ok()?;
            self.stale_base(&worker).await
        })
    }

    /// `session_search`: search the past worker and lead transcripts, or read
    /// one message by its source and zero-based sequence number.
    async fn session_search(&self, args: Value) -> ToolResult {
        let Some(state_dir) = self.persistence.path.parent().map(Path::to_path_buf) else {
            return ToolResult::error("session_search cannot find the team's state directory");
        };
        session_search_answer(state_dir, args, SESSION_SEARCH_LEAD_MAX_LIMIT).await
    }

    /// `history_query`: answer one read-only SELECT or WITH statement over the
    /// project's own history files, or describe the tables when no statement is
    /// given. SQLite is synchronous and a cache miss reads about 6 MB, so the
    /// work runs on a blocking thread.
    async fn history_query(&self, args: Value) -> ToolResult {
        let sql = args
            .get("sql")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|sql| !sql.is_empty())
            .map(str::to_string);
        let root = self.workspace_root.clone();
        let task = tokio::task::spawn_blocking(move || {
            let db = history_db_for(&root)?;
            match sql {
                Some(sql) => db.query(&sql),
                None => Ok(db.describe()),
            }
        })
        .await;
        match task {
            Ok(Ok(output)) => ToolResult::success(output),
            Ok(Err(error)) => ToolResult::error(error),
            Err(error) => ToolResult::error(format!("history_query task failed: {error}")),
        }
    }
}

/// How long one built history database is reused while its source files stay
/// unchanged: a second `history_query` within this window skips the reload.
const HISTORY_CACHE_TTL: Duration = Duration::from_secs(30);

/// The project files the history database is built from, relative to the
/// project root: the three JSONL logs, the team ledger, the plan board and the
/// backlog (the six files `HistoryDb::load` reads).
const HISTORY_SOURCES: &[&[&str]] = &[
    &[".coding", "logs", "trace-index.jsonl"],
    &[".coding", "laya", "dispatch_routing.jsonl"],
    &[".coding", "reviews", "findings.jsonl"],
    &[".coding", "mnemo2", "team.json"],
    &[".coding", "plans", "board.json"],
    &[".coding", "backlog.jsonl"],
];

/// One source file's fingerprint: its path plus its length and modification
/// time, or `None` when the file is absent (an absent file is a stable
/// fingerprint too).
type FileStamp = (std::path::PathBuf, Option<(u64, Option<std::time::SystemTime>)>);

/// One built history database and the source-file fingerprints it came from.
struct CachedHistory {
    /// The six source files' fingerprints, in [`HISTORY_SOURCES`] order.
    fingerprint: Vec<FileStamp>,
    /// When the database was built.
    built_at: Instant,
    /// The in-memory database itself.
    db: Arc<HistoryDb>,
}

/// The most recently built history database, reused while the source files are
/// unchanged and it is younger than [`HISTORY_CACHE_TTL`].
static HISTORY_CACHE: OnceLock<Mutex<Option<CachedHistory>>> = OnceLock::new();

/// How many history databases were built, so a test can prove a call reused the
/// cache instead of reloading the files.
#[cfg(test)]
static HISTORY_BUILDS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The project's history database: the cached one while `root`'s source files
/// are unchanged and it is younger than [`HISTORY_CACHE_TTL`], otherwise a
/// fresh in-memory database. Blocking: a miss reads the project's files, so the
/// caller runs it off the async runtime.
fn history_db_for(root: &Path) -> Result<Arc<HistoryDb>, String> {
    let fingerprint = history_fingerprint(root);
    let cache = HISTORY_CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = guard.as_ref() {
            if entry.fingerprint == fingerprint && entry.built_at.elapsed() < HISTORY_CACHE_TTL {
                return Ok(Arc::clone(&entry.db));
            }
        }
    }
    let db = Arc::new(HistoryDb::load(root)?);
    #[cfg(test)]
    HISTORY_BUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
    *guard = Some(CachedHistory {
        fingerprint,
        built_at: Instant::now(),
        db: Arc::clone(&db),
    });
    Ok(db)
}

/// Each source file's [`FileStamp`], in [`HISTORY_SOURCES`] order.
fn history_fingerprint(root: &Path) -> Vec<FileStamp> {
    HISTORY_SOURCES
        .iter()
        .map(|segments| {
            let mut path = root.to_path_buf();
            for segment in *segments {
                path.push(segment);
            }
            let stamp = std::fs::metadata(&path)
                .ok()
                .map(|meta| (meta.len(), meta.modified().ok()));
            (path, stamp)
        })
        .collect()
}

/// How many history databases were built in this process. Tests only.
#[cfg(test)]
pub(super) fn history_builds() -> usize {
    HISTORY_BUILDS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Serializes the `history_query` tests: the cache is one process-wide entry,
/// so two tests building at once would evict each other's.
#[cfg(test)]
pub(super) async fn history_test_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    LOCK.lock().await
}

/// How many characters of hit lines one `session_search` answer carries; the
/// header and the cut notice always show.
const SESSION_SEARCH_OUTPUT_CHARS: usize = 6_144;

/// Answer one `session_search` call against `state_dir`'s transcript index.
///
/// The lead's method and the worker host tool share this one implementation
/// (plan 5d3e19ac); only the hit cap differs. `max_limit` caps the hit count:
/// a `limit` argument is clamped to `1..=max_limit`, and defaults to half the
/// cap clamped to `1..=10` — 10 for the lead's 30 and 5 for a worker's 10.
/// With `query` the answer is the matching messages; with `worker` and `seq`
/// and no query, that one message; otherwise the usage line. The index work
/// runs on a blocking thread.
pub(super) async fn session_search_answer(
    state_dir: PathBuf,
    args: Value,
    max_limit: usize,
) -> ToolResult {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .map(str::to_string);
    let worker = args
        .get("worker")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|worker| !worker.is_empty())
        .map(str::to_string);
    let seq = args
        .get("seq")
        .and_then(Value::as_u64)
        .and_then(|seq| usize::try_from(seq).ok());
    let default_limit = (max_limit / 2).clamp(1, 10);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|limit| usize::try_from(limit).ok())
        .unwrap_or(default_limit)
        .clamp(1, max_limit.max(1));
    let index_path = state_dir.join("transcript_index.db");
    let sources = transcript_sources(&state_dir);
    let task = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let mut index = TranscriptIndex::open(&index_path)?;
        let report = index.sync(&sources);
        if let Some(query) = query {
            // A worker with a query narrows the search; seq is ignored.
            let hits = index.search(&query, worker.as_deref(), limit)?;
            Ok(format_search_hits(&hits, &report))
        } else if let (Some(worker), Some(seq)) = (worker, seq) {
            match index.message(&worker, seq)? {
                Some(hit) => Ok(format_one_message(&index, &hit)),
                None => Ok(format!("No message #{seq} in {worker}.")),
            }
        } else {
            Err(session_search_usage())
        }
    })
    .await;
    match task {
        Ok(Ok(output)) => ToolResult::success(output),
        Ok(Err(error)) => ToolResult::error(error),
        Err(error) => ToolResult::error(format!("session_search task failed: {error}")),
    }
}

/// The transcript files a team's state directory holds: every
/// `transcripts/<worker id>.json`, plus `lead.json` as the `lead` source.
fn transcript_sources(state_dir: &std::path::Path) -> Vec<TranscriptSource> {
    let mut sources = Vec::new();
    if let Ok(entries) = std::fs::read_dir(state_dir.join("transcripts")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            sources.push(TranscriptSource {
                name: name.to_string(),
                path,
            });
        }
    }
    sources.sort_by(|left, right| left.name.cmp(&right.name));
    let lead = state_dir.join("lead.json");
    if lead.is_file() {
        sources.push(TranscriptSource {
            name: "lead".to_string(),
            path: lead,
        });
    }
    sources
}

/// The `session_search` answer for a query: one line per hit under a match
/// count, with the unreadable-source notice on the first line.
fn format_search_hits(hits: &[TranscriptHit], report: &SyncReport) -> String {
    let mut out = format!("{} matches", hits.len());
    if !report.unreadable.is_empty() {
        out.push_str(&format!(
            " ({} transcripts unreadable: {})",
            report.unreadable.len(),
            report.unreadable.join(", ")
        ));
    }
    let mut used = 0;
    let mut cut = false;
    for hit in hits {
        let line = format!("\n{} #{} {}: {}", hit.source, hit.seq, hit.role, hit.text);
        let chars = line.chars().count();
        if used + chars > SESSION_SEARCH_OUTPUT_CHARS {
            cut = true;
            break;
        }
        used += chars;
        out.push_str(&line);
    }
    if cut {
        out.push_str("\n[cut: output reached 6144 characters; narrow the query or pass a worker and seq]");
    }
    out
}

/// The `session_search` answer for one message: its address and stored text,
/// then the sequence numbers that exist next to it.
fn format_one_message(index: &TranscriptIndex, hit: &TranscriptHit) -> String {
    let mut out = format!("{} #{} {}\n{}", hit.source, hit.seq, hit.role, hit.text);
    let mut neighbours = Vec::new();
    if hit.seq > 0 && matches!(index.message(&hit.source, hit.seq - 1), Ok(Some(_))) {
        neighbours.push(hit.seq - 1);
    }
    if matches!(index.message(&hit.source, hit.seq + 1), Ok(Some(_))) {
        neighbours.push(hit.seq + 1);
    }
    if !neighbours.is_empty() {
        let numbers: Vec<String> = neighbours.iter().map(|seq| format!("#{seq}")).collect();
        out.push_str(&format!("\nNeighbouring messages: {}.", numbers.join(", ")));
    }
    out
}

/// How to call `session_search` when the arguments name neither a search nor
/// one message.
fn session_search_usage() -> String {
    "session_search needs a query to search, or both worker and seq to read one message. \
     Example: {\"query\": \"flaky test\", \"worker\": \"agent-abc\"} or \
     {\"worker\": \"lead\", \"seq\": 42}."
        .to_string()
}

/// Strip every transcript, plus the transcript-revision bookkeeping only the
/// window's own sync uses, from a tool answer handed to a lead session or an
/// external client.
fn without_transcripts(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.remove("transcript");
            object.remove("transcript_revs");
            object.remove("omitted_transcripts");
            for (key, nested) in object.iter_mut() {
                // The `agent` object's `transcript` is the agent's file path,
                // not a conversation.
                if key != "agent" {
                    without_transcripts(nested);
                }
            }
        }
        Value::Array(items) => {
            for nested in items {
                without_transcripts(nested);
            }
        }
        _ => {}
    }
}

/// The parts of a worker's `team_status` record that `include` can ask for,
/// in the order `more` names them (plan c269d250). `check_runs` asks for the
/// machine's full recent check runs instead of the short summary.
pub(super) const STATUS_PARTS: [&str; 9] = [
    "opening_prompt",
    "brief",
    "findings",
    "checks",
    "review",
    "routing",
    "agent",
    "stale_overlap",
    "check_runs",
];

/// The `include` names of a `team_status` call that are [`STATUS_PARTS`].
fn status_include(args: &Value) -> Vec<String> {
    args.get("include")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .filter(|name| STATUS_PARTS.contains(name))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The record fields `team_status` with `detail` leaves out unless `include`
/// names them (plan 55ffe93e step 5): a worker's opening prompt and brief
/// repeat the plan, and the lead already has both.
const DETAIL_LONG_FIELDS: [&str; 2] = ["opening_prompt", "brief"];

/// Drop each worker entry's [`DETAIL_LONG_FIELDS`] that `include` does not
/// name. The short entry adds only the parts `include` names, so only `detail`
/// changes here.
fn without_long_fields(entries: &mut Value, include: &[String]) {
    let Value::Array(entries) = entries else {
        return;
    };
    for object in entries.iter_mut().filter_map(Value::as_object_mut) {
        for field in DETAIL_LONG_FIELDS {
            if !include.iter().any(|name| name == field) {
                object.remove(field);
            }
        }
    }
}

/// Who leads the team in a `team_status` answer: an external Claude Code
/// session that leads or idled out, or the in-app lead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct TeamLeadStatus {
    /// `external` while a Claude Code session leads or has idled out;
    /// `in_app` when no external session has taken the team.
    pub(super) kind: &'static str,
    /// Whether an external lead is attached right now.
    pub(super) attached: bool,
    /// Unix epoch milliseconds it attached, while attached.
    pub(super) since_ms: Option<u64>,
    /// Unix epoch milliseconds it was released for silence, while idle.
    pub(super) idle_since_ms: Option<u64>,
}

/// The first eight characters of a commit id: enough to tell tips apart
/// without repeating a full hash in every answer.
fn tip_prefix(tip: &str) -> String {
    tip.chars().take(8).collect()
}

/// The refusal for a host name outside [`valid_host_name`].
const HOST_NAME_REFUSAL: &str =
    "a host name may use letters, digits, '.', '_' and '-' (at most 64)";

/// Whether `name` matches `^[A-Za-z0-9._-]{1,64}$`: a host name travels into
/// the `mnemo2-node pair` command the lead shows the user, so nothing a shell
/// would treat specially is accepted.
fn valid_host_name(name: &str) -> bool {
    // A leading '-' would read as a flag in the `mnemo2-node pair` command.
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// team_dispatch's tool timeout: provisioning the worktree and starting the
/// session, with the old routing budget kept as headroom.
pub(super) fn team_dispatch_timeout_ms() -> u64 {
    48_000
}

/// One worker's status views: the whole record and today's compact entry,
/// each with the derived fields already added (plan c269d250).
struct StatusView {
    /// The whole record (`detail: true`), with `agent`, `cost_micros`,
    /// `agent_phase`, `stale_base` and `stale_overlap` added.
    full: Value,
    /// Today's compact entry, with the same derived fields and `hint`.
    compact: Value,
}

/// The short worker entry `team_status` answers with and the other team tools
/// put in their replies (plan c269d250): what the lead acts on.
///
/// `compact` is today's compact view with its `agent` and stale fields already
/// added; `full` is the whole record view with the same fields, which
/// `include` draws each named part from. `check_runs` is not a worker part.
pub(super) fn short_entry(compact: &Value, full: &Value, include: &[String]) -> Value {
    let mut entry = compact.clone();
    let Some(object) = entry.as_object_mut() else {
        return entry;
    };
    let merged = object.get("status").and_then(Value::as_str) == Some("merged");
    if merged {
        // A merged worker keeps only what the lead acts on: who it is, its
        // plan step and merge commit, and an error such as a cleanup that did
        // not finish ("merged, but ...").
        let keep = [
            "id", "kind", "status", "model", "plan_id", "plan_step", "merge", "error",
        ];
        object.retain(|key, value| keep.contains(&key.as_str()) && !value.is_null());
    } else {
        // Null fields say nothing; an empty findings or checks list does, so
        // those stay.
        object.retain(|_, value| !value.is_null());
        if object.get("name") == object.get("id") {
            object.remove("name");
        }
        // `routing` is a part the lead asks for with `include`.
        object.remove("routing");
        if let Some(review) = object.get_mut("review").and_then(Value::as_object_mut) {
            let summary = review
                .get("summary")
                .and_then(Value::as_str)
                .map(short_summary);
            let tip = review.get("tip").cloned();
            let lane = review.get("lane").cloned();
            let mut short = serde_json::Map::new();
            if let Some(summary) = summary {
                short.insert("summary".to_string(), json!(summary));
            }
            if let Some(tip) = tip {
                short.insert("tip".to_string(), tip);
            }
            if let Some(lane) = lane {
                short.insert("lane".to_string(), lane);
            }
            *review = short;
        }
        if let Some(agent) = object.get_mut("agent").and_then(Value::as_object_mut) {
            let keep = [
                "id",
                "transcript",
                "last_activity_ms",
                "tool_calls",
                "tokens",
                "finished",
                "stalled",
            ];
            let waiting =
                agent.get("waiting_on_background").and_then(Value::as_bool) == Some(true);
            agent.retain(|key, value| {
                (keep.contains(&key.as_str()) || key == "waiting_on_background")
                    && !value.is_null()
            });
            if !waiting {
                agent.remove("waiting_on_background");
            }
        }
        let more = object
            .get("stale_overlap")
            .and_then(Value::as_array)
            .map(|overlap| overlap.len().saturating_sub(5))
            .filter(|more| *more > 0);
        if let Some(more) = more {
            if let Some(overlap) = object.get_mut("stale_overlap").and_then(Value::as_array_mut) {
                overlap.truncate(5);
            }
            object.insert("stale_overlap_more".to_string(), json!(more));
        }
        if full.get("review_risk").and_then(Value::as_str) == Some("high") {
            object.insert("review_risk".to_string(), json!("high"));
        }
    }
    // A named part comes back whole, as `detail` returns it, for an open and a
    // merged worker alike.
    for part in STATUS_PARTS {
        if part == "check_runs" || !include.iter().any(|name| name == part) {
            continue;
        }
        if let Some(value) = full.get(part) {
            object.insert(part.to_string(), value.clone());
        }
    }
    if include.iter().any(|name| name == "stale_overlap") {
        object.remove("stale_overlap_more");
    }
    entry
}

/// A review summary cut to 160 characters with `…` at the end when it was
/// longer, cut on a character boundary.
fn short_summary(summary: &str) -> String {
    let mut chars = summary.chars();
    let head: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        summary.to_string()
    }
}

/// One worker's record view for `team_status`: with `detail` the whole record
/// (the conversation included, as `data` keeps it), otherwise a copy whose
/// conversation is empty. A plain `status` answer only looks up the named
/// parts in this view, so serializing the conversation there would copy every
/// worker's transcript on every call (plan c269d250). Cloning a record shares
/// its conversation, so the copy is cheap.
pub(super) fn status_record_view(worker: &WorkerRecord, detail: bool) -> Value {
    if detail {
        return worker_status_view(worker, true);
    }
    let mut plain = worker.clone();
    plain.transcript = Arc::new(Transcript::default());
    worker_status_view(&plain, true)
}

/// One worker as `team_status` reports it: the compact entry the lead reads
/// by default, or the whole record on `detail`. Transcripts are dropped from
/// the text of both forms by [`without_transcripts`].
pub(super) fn worker_status_view(worker: &WorkerRecord, detail: bool) -> Value {
    if detail {
        return serde_json::to_value(worker).unwrap_or(Value::Null);
    }
    let findings = worker
        .findings
        .iter()
        .filter(|finding| finding.status == "open")
        .map(|finding| {
            json!({
                "id": finding.id,
                "title": finding.title,
                "severity": finding.severity,
                "file": finding.file,
                "line": finding.line,
            })
        })
        .collect::<Vec<_>>();
    let checks = worker
        .checks
        .iter()
        .map(|check| {
            json!({
                "name": check.name,
                "status": check.status,
                "tip": tip_prefix(&check.tip),
            })
        })
        .collect::<Vec<_>>();
    // The observed model id beats the selected spec: it is what actually ran.
    // A Claude Code agent worker shows the agent it runs as: it has no
    // session, so its selected spec never ran.
    let model = worker
        .claude_agent
        .as_ref()
        .map(|agent| format!("claude-code/{agent}"))
        .or_else(|| {
            worker
                .model_id
                .as_ref()
                .or(worker.model.as_ref())
                .cloned()
        });
    let mut view = json!({
        "id": worker.id,
        "name": worker.name,
        "status": worker.status,
        "kind": worker.kind,
        "tier": worker.tier,
        "model": model,
        "plan_id": worker.plan_id,
        "plan_step": worker.plan_step,
        "branch": worker.branch,
        "worktree": worker.worktree,
        "error": worker.error,
        "pending": worker.pending,
        "findings": findings,
        "checks": checks,
        "cost_micros": worker.total_cost_micros(),
        "last_activity_ms": worker.last_activity_ms,
    });
    if let Some(routing) = &worker.routing {
        view["routing"] = json!(routing);
    }
    if let Some(review) = &worker.review {
        let mut review_view = json!({
            "summary": review.summary,
            "tip": tip_prefix(&review.tip),
        });
        if let Some(lane) = &review.lane {
            // Which lane accepted this review — "light review: …" or
            // "full review: …" — so the lead knows which evidence applied.
            review_view["lane"] = json!(lane);
        }
        view["review"] = review_view;
    }
    if let Some(merge) = &worker.merge {
        view["merge"] = json!({ "commit": merge.commit });
    }
    // Which computer runs the worker, and how long its host has been away
    // (plan 9a2f4b67): a local worker always reads "local".
    view["host"] = json!(worker.host_label());
    // Only a worker that can still run a turn waits on an away host: a
    // finished one shows its host without an away age (plan e8cb5112, step 2).
    // An interrupted worker counts with the active ones — the away state
    // decides whether its turn can be resumed there — without widening
    // `is_active`, which the host-loss handling relies on.
    let waiting_on_host = super::is_active(worker.status)
        || worker.status == WorkerStatus::Interrupted;
    if let Some(offline_since) = worker
        .remote
        .as_ref()
        .filter(|_| waiting_on_host)
        .and_then(|remote| remote.offline_since_ms)
    {
        let now = u64::try_from(phase3::now_ms()).unwrap_or(u64::MAX);
        view["host_offline_s"] = json!(now.saturating_sub(offline_since) / 1000);
    }
    if !worker.tool_errors.is_empty() {
        view["tool_errors"] = json!(worker.tool_errors);
    }
    view
}

/// The `team_status` answer: the worker entries under `result` (an array, as
/// existing readers expect) with the lead's own state next to it, plus the
/// OpenSpec hygiene line when the project has any (decision D10).
fn team_status_result(
    result: Result<Vec<StatusView>, String>,
    lead: TeamLeadStatus,
    detail: bool,
    check_activity: Value,
    spec_hygiene: Option<String>,
    include: &[String],
    has_runs: bool,
) -> ToolResult {
    let views = match result {
        Ok(views) => views,
        Err(err) => return team_tool_error(err),
    };
    // `data` keeps what it always carried for internal callers: the whole
    // record on `detail`, the compact entry otherwise.
    let data = Value::Array(
        views
            .iter()
            .map(|view| {
                if detail {
                    view.full.clone()
                } else {
                    view.compact.clone()
                }
            })
            .collect(),
    );
    let mut reported = Value::Array(
        views
            .iter()
            .map(|view| {
                if detail {
                    view.full.clone()
                } else {
                    short_entry(&view.compact, &view.full, include)
                }
            })
            .collect(),
    );
    without_transcripts(&mut reported);
    if detail {
        without_long_fields(&mut reported, include);
    }
    // The parts left out of this answer, in `STATUS_PARTS` order. Without
    // `detail` that is each worker part some answered worker has; `check_runs`
    // is named on `detail` too, whose `check_activity` is the short form.
    let mut more: Vec<&str> = Vec::new();
    for part in STATUS_PARTS {
        if include.iter().any(|name| name == part) {
            continue;
        }
        let named = match part {
            "opening_prompt" | "brief" => false,
            "check_runs" => has_runs,
            _ => {
                !detail
                    && views
                        .iter()
                        .any(|view| part_present(view.full.get(part)))
            }
        };
        if named {
            more.push(part);
        }
    }
    let mut payload = json!({
        "action": "team_status",
        "result": reported,
        "lead": lead,
        "check_activity": check_activity,
    });
    if let Some(object) = payload.as_object_mut() {
        if let Some(line) = spec_hygiene {
            object.insert("spec_hygiene".to_string(), Value::String(line));
        }
        if !more.is_empty() {
            object.insert("more".to_string(), json!(more));
        }
    }
    let output = serde_json::to_string(&payload).unwrap_or_else(|_| "team_status".to_string());
    ToolResult::success(output).with_data(data)
}

/// Whether a record field is present enough for `more` to name it: not null
/// and not empty.
fn part_present(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// The one failure every team tool answers with: the lead reads the message,
/// while `data` keeps the machine-readable kind.
pub(super) fn team_tool_error(err: String) -> ToolResult {
    ToolResult::error(err.clone()).with_data(json!({
        "error_kind": "domain",
        "message": err,
    }))
}

/// One worker as a team tool answers it: the text carries the compact entry
/// (the answer lands in the lead's own context), while `data` keeps the whole
/// record for internal callers. `team_status` with `detail: true` serves the
/// whole record in the text when the lead asks for it.
fn worker_answer(worker: &WorkerRecord, action: &str) -> ToolResult {
    let data = serde_json::to_value(worker).unwrap_or(Value::Null);
    let mut reported = short_entry(&worker_status_view(worker, false), &data, &[]);
    without_transcripts(&mut reported);
    let output = serde_json::to_string(&json!({"action": action, "result": reported}))
        .unwrap_or_else(|_| action.to_string());
    let output = if worker.spec_warnings.is_empty() {
        output
    } else {
        format!("{output}\n{}", worker.spec_warnings.join("\n"))
    };
    ToolResult::success(output).with_data(data)
}

/// The `team_resume` answer when the move handed the worker's step to the
/// lead's Claude Code agent: the worker entry beside the `claude_agent` block,
/// in the result and in `data`, the way a dispatch answers.
fn agent_handoff_answer(worker: &WorkerRecord, block: Value) -> ToolResult {
    let mut reported = worker_status_view(worker, false);
    without_transcripts(&mut reported);
    let output = serde_json::to_string(&json!({
        "action": "team_resume",
        "result": {"worker": reported, "claude_agent": block},
    }))
    .unwrap_or_else(|_| "team_resume".to_string());
    let output = format!(
        "{output}\n{} now runs as a Claude Code agent: launch your Agent with the claude_agent block (prompt unchanged); Mnemo finishes the worker when the agent ends.",
        worker.id
    );
    let data = serde_json::to_value(worker).unwrap_or(Value::Null);
    ToolResult::success(output).with_data(json!({"worker": data, "claude_agent": block}))
}

/// The `team_resume` answer when the move handed the step of a worker on a host
/// to a Claude Code session there (plan 5e64ccd5): the worker entry beside the
/// `claude_session` block, in the result and in `data`, with the instruction
/// the dispatch of such a worker gives.
fn session_handoff_answer(worker: &WorkerRecord, block: Value) -> ToolResult {
    let mut reported = worker_status_view(worker, false);
    without_transcripts(&mut reported);
    let output = serde_json::to_string(&json!({
        "action": "team_resume",
        "result": {"worker": reported, "claude_session": block},
    }))
    .unwrap_or_else(|_| "team_resume".to_string());
    let node = block["node"].as_str().unwrap_or_default();
    let ssh = block["host"].as_str().unwrap_or_default();
    let output = format!(
        "{output}\n{id} moves to host {node} as a Claude Code session over SSH connection '{ssh}'. The user approved Claude workers on '{ssh}' by linking it: call start_session with the claude_session block's fields unchanged (target \"ssh\", host, cwd, use_worktree false, context \"fresh\", initiation \"user_asked\", name, title, model, effort, background, prompt, wake_when_done true), then call team_agent_started with worker_id and the session id start_session returned. Mnemo follows the session's transcript on the host and finishes the worker when the session ends its turn.",
        id = worker.id
    );
    let data = serde_json::to_value(worker).unwrap_or(Value::Null);
    ToolResult::success(output).with_data(json!({"worker": data, "claude_session": block}))
}

/// The `team_message` or `team_route_fix` answer for a worker that runs as a
/// Claude Code agent (plan ca7f2177 decision 5): Mnemo recorded the message
/// or the fix round, and the lead passes the text on to its agent. The
/// `continue_agent` block `{agent_id, worktree, message}` is in the result
/// and in `data`; the text says how to continue, with the message below it.
///
/// A worker on a host (plan 5e64ccd5) continues in its Claude Code session
/// there: the `continue_session` block `{session, host, message}` names the
/// session (the one `team_agent_started` recorded, else the session name its
/// start used) and the SSH connection, and never carries a launch token.
fn continue_agent_answer(worker: &WorkerRecord, action: &str, token: Option<&str>) -> ToolResult {
    let message = worker
        .inbox
        .last()
        .map(|entry| entry.text.clone())
        .unwrap_or_default();
    if let Some(remote) = worker.remote.as_ref() {
        let session = worker
            .claude_session
            .clone()
            .unwrap_or_else(|| session_name(&worker.id));
        let block = json!({
            "session": session,
            "host": remote.ssh,
            "message": message,
        });
        let mut reported = worker_status_view(worker, false);
        without_transcripts(&mut reported);
        let output = serde_json::to_string(&json!({
            "action": action,
            "result": {"worker": reported, "continue_session": block},
        }))
        .unwrap_or_else(|_| action.to_string());
        let how = format!(
            "Continue {id}'s Claude Code session on host {node} with SendMessage to {session}, sending the message below; Mnemo finishes the worker when the session ends its turn.",
            id = worker.id,
            node = remote.node_name,
        );
        let data = serde_json::to_value(worker).unwrap_or(Value::Null);
        return ToolResult::success(format!("{output}\n{how}\n\n{message}"))
            .with_data(json!({"worker": data, "continue_session": block}));
    }
    // A message for a new agent carries the launch token on its first line.
    let message = with_launch_token(message, token);
    let block = json!({
        "agent_id": worker.claude_agent_id,
        "worktree": worker.worktree,
        "message": message,
    });
    let mut reported = worker_status_view(worker, false);
    without_transcripts(&mut reported);
    let output = serde_json::to_string(&json!({
        "action": action,
        "result": {"worker": reported, "continue_agent": block},
    }))
    .unwrap_or_else(|_| action.to_string());
    let how = match worker.claude_agent_id.as_deref() {
        Some(agent_id) => format!(
            "Continue {}'s Claude Code agent with SendMessage to {agent_id}, sending the message below; Mnemo finishes the worker when the agent ends.",
            worker.id
        ),
        None => format!(
            "No agent is registered for {}: start a new Agent with isolation \"worktree\" and this message; Mnemo hands it this worker's checkout and registers it.",
            worker.id
        ),
    };
    let data = serde_json::to_value(worker).unwrap_or(Value::Null);
    ToolResult::success(format!("{output}\n{how}\n\n{message}"))
        .with_data(json!({"worker": data, "continue_agent": block}))
}

/// Whether `audit` is a follow-up audit bound to its earlier audit's Claude
/// Code agent that has not reported yet (plan cda8cd3c decision 5): the lead
/// continues that agent instead of launching one.
fn continues_audit_agent(audit: &WorkerRecord) -> bool {
    audit.kind == "audit"
        && audit.audit_previous.is_some()
        && audit.claude_agent.is_some()
        && audit.claude_agent_id.is_some()
        && audit.remote.is_none()
        && audit.status == WorkerStatus::Working
}

/// The `team_audit_dispatch` answer for a follow-up audit that continues the
/// earlier audit's Claude Code agent: no `claude_agent` launch block, but a
/// `continue_agent` block `{continue_agent, worktree, message, instruction}`
/// whose message points at the follow-up brief written to the audit's prompt
/// file (the full text stays in the block when that write fails), never with a
/// launch token. The text after the JSON receipt says how to continue.
fn continue_audit_agent_answer(
    root: &Path,
    audit: &WorkerRecord,
    reused: bool,
    continuation: &str,
) -> ToolResult {
    let agent_id = audit.claude_agent_id.clone().unwrap_or_default();
    let full = super::record::continued_audit_agent_prompt(audit);
    let file = super::dispatch::agent_prompt_file(root, &audit.id);
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&file, &full));
    let message = match written {
        Ok(()) => super::record::continued_audit_agent_pointer(audit, &file),
        Err(error) => {
            eprintln!(
                "team: could not write {}'s follow-up audit prompt to {}: {error}",
                audit.id,
                file.display()
            );
            full
        }
    };
    let instruction =
        format!("SendMessage to {agent_id} with this message; do not launch a new agent. Mnemo finishes audit {} when that agent ends.", audit.id);
    let block = json!({
        "continue_agent": agent_id,
        "worktree": audit.worktree,
        "message": message,
        "instruction": instruction,
    });
    let mut reported = worker_status_view(audit, false);
    without_transcripts(&mut reported);
    let output = serde_json::to_string(&json!({
        "action": "team_audit_dispatch",
        "result": {
            "worker": reported,
            "reused": reused,
            "claude_agent": Value::Null,
            "continue_agent": block,
            "continuation": continuation,
        },
    }))
    .unwrap_or_else(|_| "team_audit_dispatch".to_string());
    let data = serde_json::to_value(audit).unwrap_or(Value::Null);
    ToolResult::success(format!("{output}\n{instruction}\n\n{message}")).with_data(json!({
        "worker": data,
        "reused": reused,
        "claude_agent": Value::Null,
        "continue_agent": block,
        "continuation": continuation,
    }))
}

/// The line a call adds when it replaced a call queued for the same worker.
fn replaced_line(tool: &str, worker_id: &str) -> String {
    format!("The queued {tool} for {worker_id} is dropped: this call replaces it.")
}

/// A team tool answer for one worker.
fn worker_result(result: Result<WorkerRecord, String>, action: &str) -> ToolResult {
    match result {
        Ok(worker) => worker_answer(&worker, action),
        Err(err) => team_tool_error(err),
    }
}

/// The finding categories in use and their worker counts, for the lead
/// reading a fresh review; `None` until some review names a category.
fn finding_categories_line(root: &Path) -> Option<String> {
    let counts = findings_ledger::category_counts(&findings_ledger::read_rows(root));
    if counts.is_empty() {
        return None;
    }
    let listed = counts
        .iter()
        .take(10)
        .map(|(category, count)| format!("{category} ({count})"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("Finding categories in use: {listed}"))
}

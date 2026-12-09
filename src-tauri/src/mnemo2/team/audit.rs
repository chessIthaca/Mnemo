// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Independent audits: the read-only audit worker dispatch plus the
//! brief and linkage helpers that path needs.

use mnemo::project::git_seam::{Git, StatusEntry, Untracked};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use mnemo::app::worktrees::{
    agent_branch, agent_short_id, is_pool_checkout, provision_agent_checkout,
    release_pool_checkout, rollback_agent_checkout,
};

use crate::mnemo2::phase3;
use crate::mnemo2::phase3::ReviewEvidence;

use super::placement::{Placement, PlacementRequest};
use super::record::{
    audit_ended_unusable, audit_finished, audit_finished_error, validate_worker_id, MessageSender, WorkerRecord,
    WorkerStatus,
};
use super::routing::{tier_ids, ClaudeAgentDispatch};
use super::TeamRuntime;

/// How long the agent gate's auto-approval of an audit launch lets the
/// WorktreeCreate claim hand that launch the audit's checkout: the claim
/// follows the approval within the same Agent call, so a few seconds cover
/// it, and an approval whose launch never started cannot be used later.
/// The agent gate's refusal while an approval is pending names this window.
pub(super) const AUDIT_LAUNCH_APPROVAL: std::time::Duration = std::time::Duration::from_secs(10);

/// The WorktreeCreate claim's refusal for a waiting audit without a fresh
/// launch approval (plan c0387e12).
pub(super) fn unapproved_audit_claim(audit_id: &str) -> String {
    format!(
        "Audit {audit_id} waits for its read-only agent, and this worktree was not created by its approved launch (or the approval expired, or Mnemo restarted since). Relaunch the audit agent with its claude_agent block unchanged (subagent_type \"{}\", isolation \"worktree\", the prompt with its launch token line), or team_stop {audit_id} to cancel the audit.",
        super::record::AUDIT_SUBAGENT_TYPE
    )
}

/// The WorktreeCreate claim's refusal while an audit launch approval is
/// pending for an audit that no longer waits for its agent: the approved
/// launch must not fall back to an ordinary worktree, nor take another
/// worker's checkout.
pub(super) fn stale_audit_approval_claim(audit_id: &str) -> String {
    format!(
        "Mnemo approved audit {audit_id}'s launch, but the audit no longer waits for its agent (its agent already has the checkout, or the audit stopped), so this agent gets no worktree. team_status shows the audit."
    )
}

/// What `team_agent_started` answers for an audit (plan c0387e12): its agent
/// registers itself when Mnemo hands it the audit's checkout at launch, so
/// no other registration is accepted.
pub(super) fn audit_agent_started_refusal(audit_id: &str) -> String {
    format!(
        "Not registered, and nothing is wrong: audit {audit_id} registers its read-only agent itself when Mnemo hands that agent the audit's checkout at launch, so team_agent_started does not apply to audits. team_status shows whether its agent is running. If it still shows awaiting_launch, launch it with its claude_agent block."
    )
}

/// One audit dispatch request ([`TeamRuntime::audit_dispatch_from`]).
pub(super) struct AuditDispatch<'a> {
    /// The implementation worker to audit.
    pub(super) worker_id: &'a str,
    /// The audit worker's stable id.
    pub(super) reviewer_id: &'a str,
    /// The ladder tier to audit on (default `high`).
    pub(super) tier: Option<&'a str>,
    /// An exact Mnemo model, when the lead named one.
    pub(super) model: Option<String>,
    /// The reasoning effort, when the lead chose one.
    pub(super) reasoning_effort: Option<String>,
    /// The lead's extra audit instructions.
    pub(super) brief: Option<String>,
    /// Start a blank audit instead of continuing this worker's earlier audit
    /// (plan cda8cd3c). `false`, the default, continues this worker's newest
    /// usable earlier audit: the new audit then carries that audit's own
    /// report and only the change since the tip it inspected.
    pub(super) fresh: bool,
    /// Who asked: only the attached external lead's audits may run as a
    /// Claude Code agent.
    pub(super) sender: MessageSender,
}

/// What one audit dispatch produced ([`TeamRuntime::audit_dispatch_from`]).
pub(super) struct AuditDispatchOutcome {
    /// The audit worker record.
    pub(super) record: WorkerRecord,
    /// Whether an existing audit record at this tip was reused (a retried
    /// `reviewer_id`) instead of a new record created.
    pub(super) reused: bool,
    /// Whether this dispatch continued an earlier audit, and why not when it
    /// did not.
    pub(super) continuation: AuditContinuation,
}

/// What an audit dispatch did about continuing an earlier audit of the same
/// implementation worker (plan cda8cd3c). A follow-up is a new record at the
/// new tip, so review linkage and staleness rules apply to it as to any audit.
pub(super) enum AuditContinuation {
    /// The new audit continues that earlier audit: its record names it in
    /// `audit_previous`, and its brief carries the earlier audit's own report
    /// and only the change since the tip it inspected.
    Continued(String),
    /// A blank audit ran; the reason tells the lead why nothing continued.
    Fresh(String),
}

impl AuditContinuation {
    /// The line the dispatch answer carries, so the lead knows which happened.
    pub(super) fn line(&self) -> String {
        match self {
            Self::Continued(id) => format!("continues audit {id}"),
            Self::Fresh(reason) => format!("fresh audit ({reason})"),
        }
    }
}

/// The earlier audit's Claude Code agent a follow-up audit continues (plan
/// cda8cd3c decision 5): the lead sends it the follow-up with SendMessage
/// instead of launching a new agent, so no launch token and no WorktreeCreate
/// claim register it; the new record is bound to it at dispatch.
pub(super) struct ContinuedAgent {
    /// The earlier audit's agent.
    agent_id: String,
    /// The Claude Code model that agent runs on: a continued agent keeps it.
    model: Option<String>,
    /// That agent's transcript file.
    transcript: String,
    /// The transcript's end at dispatch: the new audit's run floor, so only
    /// what the agent writes after the continuation counts for it.
    floor: u64,
}

impl ContinuedAgent {
    /// Bind the follow-up audit `record` to the continued agent: running as a
    /// Claude Code agent with its brief handed over, that agent registered, its
    /// transcript followed from `floor`, and no launch token, since nothing is
    /// launched. The earlier audit's record is left as it is.
    fn bind(&self, record: &mut WorkerRecord, agent: &ClaudeAgentDispatch) {
        let model = self.model.clone().unwrap_or_else(|| agent.model.clone());
        super::record::note_model(record, &format!("claude-code/{model}"));
        record.claude_agent = Some(model);
        record.claude_agent_effort = agent.effort.clone();
        record.tier = Some(agent.tier.clone());
        record.status = WorkerStatus::Working;
        record.brief_sent = true;
        record.compacting = false;
        record.launch_token = None;
        record.claude_session = None;
        record.claude_agent_id = Some(self.agent_id.clone());
        record.claude_agent_transcript = Some(self.transcript.clone());
        record.claude_agent_run_floor = Some(self.floor);
        // What the agent spent before this point is the earlier audit's cost.
        record.claude_agent_cost_floor = Some(self.floor);
        record.claude_agent_closed_at = None;
    }
}

/// What a reused audit record tells the lead about continuation.
fn reuse_continuation(existing: &WorkerRecord) -> AuditContinuation {
    match existing.audit_previous.clone() {
        Some(previous) => AuditContinuation::Continued(previous),
        None => AuditContinuation::Fresh(format!(
            "audit {} was already dispatched at this tip",
            existing.id
        )),
    }
}

/// The diff cap of a Mnemo-model audit brief, which the model reads as its
/// opening message.
const MODEL_AUDIT_DIFF_BYTES: usize = 48_000;
/// The diff cap of a Claude Code agent audit (plan 93ce1473): its prompt
/// travels in the dispatch answer, which must fit the lead's tool output.
const AGENT_AUDIT_DIFF_BYTES: usize = 12_000;
/// The most a Claude Code agent audit's whole prompt may hold.
const AGENT_AUDIT_PROMPT_CHARS: usize = 30_000;
/// Room kept inside [`AGENT_AUDIT_PROMPT_CHARS`] for what
/// [`super::record::audit_agent_prompt`] and the launch token line add
/// around the brief (checkout path, branch, read-only rules).
const AGENT_PROMPT_WRAPPER_BYTES: usize = 3_000;
/// Room for the visible truncation note of a cut section.
const TRUNCATION_NOTE_BYTES: usize = 200;
/// The most of the earlier audit's own report a follow-up brief carries: a
/// Mnemo-model audit reads it in its session, an agent audit in the dispatch
/// answer, so the agent gets the smaller cap (plan cda8cd3c).
const MODEL_AUDIT_REPORT_BYTES: usize = 16_000;
/// See [`MODEL_AUDIT_REPORT_BYTES`].
const AGENT_AUDIT_REPORT_BYTES: usize = 8_000;
/// The most of `git diff --name-status` a follow-up agent audit carries: it
/// opens the files in its own checkout, so the paths are what it needs.
const AGENT_AUDIT_NAMES_BYTES: usize = 2_000;

/// Who reads an audit brief: a Mnemo-model audit session, or the lead's
/// Claude Code agent, whose prompt is capped to fit the lead's tool output.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AuditReader {
    MnemoModel,
    ClaudeAgent,
}

/// Cap one brief section, keeping the cut visible to the reviewer.
fn truncate_for_brief(text: &str, limit: usize) -> String {
    truncate_with_hint(text, limit, "read the remainder in your checkout at the audited tip")
}

/// Cap `text` at `limit` bytes on a char boundary, ending with a visible
/// note that names the bytes shown and where to read the rest (`hint`).
fn truncate_with_hint(text: &str, limit: usize, hint: &str) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[truncated — {end} of {} bytes shown; {hint}]",
        &text[..end],
        text.len()
    )
}

/// Build the audit worker's opening brief: the plan context, the lead's
/// intent brief, and the target diff. It never includes the implementation
/// worker's own summary, findings, or review — the reviewer starts
/// unanchored to the implementer's conclusions.
#[expect(clippy::too_many_arguments, reason = "the git seam joins the audit brief inputs")]
async fn audit_brief_text(
    git: &dyn Git,
    root: &Path,
    target: &WorkerRecord,
    tip: &str,
    plan_id: &str,
    plan_doc: &str,
    lead_instructions: Option<&str>,
    reasoning_effort: Option<&str>,
    reader: AuditReader,
) -> Result<String, String> {
    let merge_base = super::review::merge_base_of_head(git, root, tip)
        .await
        .map_err(|err| format!("could not compute the audit's diff base: {err}"))?;
    let log = phase3::run_value(git, root, &["log", "--oneline", &format!("{merge_base}..{tip}")])
        .await
        .unwrap_or_default();
    let stat = phase3::run_value(git, root, &["diff", "--stat", &merge_base, tip])
        .await
        .unwrap_or_default();
    let diff_cap = match reader {
        AuditReader::MnemoModel => MODEL_AUDIT_DIFF_BYTES,
        AuditReader::ClaudeAgent => AGENT_AUDIT_DIFF_BYTES,
    };
    let diff = truncate_for_brief(
        &phase3::run_value(git, root, &["diff", &merge_base, tip])
            .await
            .unwrap_or_default(),
        diff_cap,
    );
    // A Claude Code audit agent cannot run git diff: it gets every changed
    // file's path to open in its checkout.
    let changed_files = match reader {
        AuditReader::MnemoModel => String::new(),
        AuditReader::ClaudeAgent => {
            let names = phase3::run_value(git, root, &["diff", "--name-status", &merge_base, tip])
                .await
                .unwrap_or_default();
            format!("### Changed files (read them in your checkout)\n\n```\n{names}\n```\n\n")
        }
    };
    let mut text = String::new();
    text.push_str("# Independent read-only audit\n\n");
    text.push_str(
        "You are a Mnemo2 independent audit worker. You did not implement this change; form your own opinion from the plan and the diff alone. You are read-only by construction: you cannot edit files, run shell commands, commit, merge, push, spawn work, ask the user, or tick plan steps. Do not try.\n\n",
    );
    text.push_str(&format!(
        "Implementation worker: {} ({}), branch `{}`, audited tip `{tip}`.\n\n",
        target.name, target.id, target.branch
    ));
    if let Some(effort) = reasoning_effort {
        text.push_str(&format!(
            "Lead-requested reasoning depth: {effort}. Plan the depth of your audit accordingly.\n\n"
        ));
    }
    text.push_str("## The lead's brief to the implementation worker (intent — not a summary of what was done)\n\n");
    text.push_str(&target.brief);
    text.push_str("\n\n");
    if let Some(instructions) = lead_instructions.filter(|value| !value.trim().is_empty()) {
        text.push_str("## Additional lead audit instructions\n\n");
        text.push_str(instructions);
        text.push_str("\n\n");
    }
    let plan_section = |doc: &str| {
        format!("## Plan context — board plan `{plan_id}`\n\n```markdown\n{doc}\n```\n\n")
    };
    let diff_section = format!(
        "## Target diff `{merge_base}..{tip}`\n\n### Commits\n\n```\n{log}\n```\n\n### Stat\n\n```\n{stat}\n```\n\n{changed_files}### Full diff\n\n```diff\n{diff}\n```\n\n"
    );
    let task = "## Your task\n\nAudit the change against the plan's intent and its acceptance scenarios where present: correctness of the real execution path, error handling, integration with neighbouring contracts and persistence, concurrency and security interactions, and whether the tests genuinely exercise the change (a passing count alone is insufficient). Report every finding with file/line evidence through message_parent, then end your turn. Never merge, never modify files, never tick plan steps; the lead adjudicates your audit on the implementation worker's review.\n";
    let plan_doc = match reader {
        AuditReader::MnemoModel => plan_doc.to_string(),
        AuditReader::ClaudeAgent => {
            // Only the plan context gives way when the prompt is still too
            // long: the header, the lead's instructions and the closing
            // rules stay whole.
            let fixed = text.len() + plan_section("").len() + diff_section.len() + task.len();
            let budget = (AGENT_AUDIT_PROMPT_CHARS - AGENT_PROMPT_WRAPPER_BYTES)
                .saturating_sub(fixed + TRUNCATION_NOTE_BYTES);
            truncate_with_hint(
                plan_doc,
                budget,
                &format!("read .coding/plans/{plan_id}.md in your checkout"),
            )
        }
    };
    text.push_str(&plan_section(&plan_doc));
    text.push_str(&diff_section);
    text.push_str(task);
    Ok(text)
}

/// The newest earlier audit of `target_id` a follow-up may continue (plan
/// cda8cd3c): an audit of this worker that delivered its report, passed its
/// read-only check, and inspected a different tip. An audit with no tip can
/// never be diffed, so it is not continued either.
fn previous_usable_audit(records: &[WorkerRecord], target_id: &str, tip: &str) -> Option<WorkerRecord> {
    records
        .iter()
        .filter(|record| record.kind == "audit")
        .filter(|record| record.audit_target.as_deref() == Some(target_id))
        .filter(|record| record.report_delivered)
        .filter(|record| record.audit_violation.is_none())
        .filter(|record| !audit_ended_unusable(record))
        .filter(|record| {
            record
                .audit_tip
                .as_deref()
                .is_some_and(|earlier| earlier != tip)
        })
        .max_by_key(|record| record.created_at_ms)
        .cloned()
}

/// Build a follow-up audit's opening brief (plan cda8cd3c): the earlier
/// audit's own report and only the change since the tip it inspected. It never
/// carries the implementation worker's summary, findings, review or the lead's
/// adjudication — a continued audit stays independent of the implementer — and
/// it does not repeat the plan document, which the continued context has.
#[expect(clippy::too_many_arguments, reason = "the git seam joins the follow-up brief inputs")]
async fn follow_up_audit_brief_text(
    git: &dyn Git,
    root: &Path,
    target: &WorkerRecord,
    previous: &WorkerRecord,
    earlier_report: &str,
    tip: &str,
    plan_id: &str,
    lead_instructions: Option<&str>,
    reasoning_effort: Option<&str>,
    reader: AuditReader,
) -> Result<String, String> {
    let old_tip = previous.audit_tip.as_deref().unwrap_or_default();
    // A fix round only adds commits, so the earlier tip is normally an ancestor
    // of the new one and the delta is `old..new`. A rebase or an integrate
    // breaks that: show the whole change against the lead branch instead, as a
    // blank audit does, and say so.
    let (base, ancestry_note) = if git.is_ancestor(root, old_tip, tip).await.unwrap_or(false) {
        (old_tip.to_string(), String::new())
    } else {
        let base = super::review::merge_base_of_head(git, root, tip)
            .await
            .map_err(|err| format!("could not compute the follow-up audit's diff base: {err}"))?;
        (
            base,
            format!(
                "The earlier tip `{old_tip}` is not an ancestor of the new tip (a rebase or an integrate moved the branch), so the change below is the whole change against the lead branch, not only the delta.\n\n"
            ),
        )
    };
    let log = phase3::run_value(git, root, &["log", "--oneline", &format!("{base}..{tip}")])
        .await
        .unwrap_or_default();
    let stat = phase3::run_value(git, root, &["diff", "--stat", &base, tip])
        .await
        .unwrap_or_default();
    // A Claude Code audit agent cannot run git diff: it gets every changed
    // file's path to open in its checkout.
    let changed_files = match reader {
        AuditReader::MnemoModel => String::new(),
        AuditReader::ClaudeAgent => {
            let names = phase3::run_value(git, root, &["diff", "--name-status", &base, tip])
                .await
                .unwrap_or_default();
            format!(
                "### Changed files (read them in your checkout)\n\n```\n{}\n```\n\n",
                truncate_with_hint(
                    &names,
                    AGENT_AUDIT_NAMES_BYTES,
                    "read the names in your checkout at the audited tip"
                )
            )
        }
    };
    let report_cap = match reader {
        AuditReader::MnemoModel => MODEL_AUDIT_REPORT_BYTES,
        AuditReader::ClaudeAgent => AGENT_AUDIT_REPORT_BYTES,
    };
    let report_inline = !earlier_report.trim().is_empty();
    let mut text = String::new();
    text.push_str("# Follow-up read-only audit\n\n");
    text.push_str(&format!(
        "You audited tip `{old_tip}` of worker {} ({}), branch `{}`, earlier; the worker has changed since, and this audit runs at the new tip `{tip}`. This is that audit continued: {} and only what changed since the tip you inspected. You did not implement this change; form your own opinion. You are read-only by construction: you cannot edit files, run shell commands, commit, merge, push, spawn work, ask the user, or tick plan steps. Do not try.\n\n",
        target.name,
        target.id,
        target.branch,
        if report_inline {
            "below is your own earlier report"
        } else {
            "your own earlier report is in your conversation above"
        }
    ));
    text.push_str(&ancestry_note);
    if let Some(effort) = reasoning_effort {
        text.push_str(&format!(
            "Lead-requested reasoning depth: {effort}. Plan the depth of your audit accordingly.\n\n"
        ));
    }
    if let Some(instructions) = lead_instructions.filter(|value| !value.trim().is_empty()) {
        text.push_str("## Additional lead audit instructions\n\n");
        text.push_str(instructions);
        text.push_str("\n\n");
    }
    if report_inline {
        text.push_str(&format!(
            "## Your earlier report\n\n```markdown\n{}\n```\n\n",
            truncate_with_hint(
                earlier_report,
                report_cap,
                "read the full report in your conversation above"
            )
        ));
    }
    let diff_section = |diff: &str| {
        format!(
            "## The change since the tip you inspected (`{base}..{tip}`)\n\n### Commits\n\n```\n{log}\n```\n\n### Stat\n\n```\n{stat}\n```\n\n{changed_files}### Full diff\n\n```diff\n{diff}\n```\n\n"
        )
    };
    let task = format!(
        "## Your task\n\n1. For every finding in your earlier report, say whether it is fixed, not fixed, or partly fixed, with file/line evidence from your checkout at tip `{tip}`.\n2. Audit the change above for new problems, with the same standard as before: correctness of the real execution path, error handling, integration with neighbouring contracts and persistence, concurrency and security interactions, and whether the tests genuinely exercise the change (a passing count alone is insufficient).\n3. Say whether the change as a whole still meets the plan — read `.coding/plans/{plan_id}.md` in your checkout; this brief does not repeat it.\n\nReport through message_parent, then end your turn. Never merge, never modify files, never tick plan steps; the lead adjudicates your audit on the implementation worker's review.\n"
    );
    let fixed = text.len() + diff_section("").len() + task.len();
    let budget = (AGENT_AUDIT_PROMPT_CHARS - AGENT_PROMPT_WRAPPER_BYTES)
        .saturating_sub(fixed + TRUNCATION_NOTE_BYTES);
    let diff_cap = match reader {
        AuditReader::MnemoModel => MODEL_AUDIT_DIFF_BYTES,
        AuditReader::ClaudeAgent => AGENT_AUDIT_DIFF_BYTES.min(budget),
    };
    let diff = truncate_for_brief(
        &phase3::run_value(git, root, &["diff", &base, tip])
            .await
            .unwrap_or_default(),
        diff_cap,
    );
    text.push_str(&diff_section(&diff));
    text.push_str(&task);
    Ok(text)
}

/// Validate the review's independent-audit linkage against the live ledger.
///
/// Any linked reviewer must be a completed audit worker that targets this
/// worker at exactly this tip: a fix commit moves the tip and makes the
/// previous audit stale, blocking review and merge until a fresh audit ran
/// at the new tip. Linking a reviewer also requires a written lead
/// adjudication of its findings.
pub(super) fn validate_audit_linkage(
    records: &[WorkerRecord],
    evidence: &ReviewEvidence,
    worker_id: &str,
    tip: &str,
) -> Result<(), String> {
    let Some(reviewer_id) = evidence
        .independent_reviewer_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
    else {
        return Ok(());
    };
    if evidence
        .audit_adjudication
        .as_deref()
        .unwrap_or("")
        .trim()
        .is_empty()
    {
        return Err(
            "linking an independent audit requires a written audit_adjudication of its findings"
                .to_string(),
        );
    }
    let audit = records
        .iter()
        .find(|record| record.id == reviewer_id)
        .ok_or_else(|| {
            format!(
                "independent reviewer '{reviewer_id}' is not a tracked worker; dispatch one with team_audit_dispatch first"
            )
        })?;
    if audit.kind != "audit" {
        return Err(format!(
            "independent reviewer '{reviewer_id}' is an implementation worker, not a read-only audit worker"
        ));
    }
    if audit.audit_target.as_deref() != Some(worker_id) {
        return Err(format!(
            "audit worker '{reviewer_id}' reviews '{}' rather than worker '{worker_id}'",
            audit.audit_target.as_deref().unwrap_or("(none)")
        ));
    }
    if audit.audit_tip.as_deref() != Some(tip) {
        return Err(format!(
            "the audit worker '{reviewer_id}' inspected tip '{}' but worker '{worker_id}' is now at tip '{tip}'; the audit is stale — dispatch a fresh audit with team_audit_dispatch at the current tip",
            audit.audit_tip.as_deref().unwrap_or("(none)")
        ));
    }
    if let Some(violation) = audit.audit_violation.as_deref() {
        return Err(format!(
            "the audit worker '{reviewer_id}' failed its unchanged-checkout check and can never be linked ({violation}); dispatch a fresh audit with team_audit_dispatch and a new reviewer_id"
        ));
    }
    // An audit is linkable once it finished with its report; a stop
    // afterwards (the close after use) keeps that. A stop of one that never
    // reported — failed, or still running — does not make it a review.
    let finished = match audit.status {
        WorkerStatus::Completed => true,
        WorkerStatus::Stopped => audit.report_delivered,
        _ => false,
    };
    if !finished {
        return Err(format!(
            "the audit worker '{reviewer_id}' is {:?}, not completed; let it finish before linking it",
            audit.status
        ));
    }
    Ok(())
}

impl TeamRuntime {
    /// Dispatch one fresh read-only independent audit of an implementation
    /// worker's current branch/tip.
    ///
    /// The audit reuses the tracked session/telemetry lifecycle: it gets its
    /// own worktree checked out at the audited branch, its own ledger record
    /// (`kind: "audit"`, no plan step), and the standard worker event pump.
    /// Its opening brief carries the implementation worker's board plan, the
    /// lead's intent brief, and the target diff — never the implementation
    /// worker's own summary, findings, or review — and its tool selection is
    /// read-only by construction: no file mutation, shell, git writes,
    /// spawning, user questions, or plan-step ticks.
    ///
    /// Idempotency: retrying the same `reviewer_id` for the same worker and
    /// the same tip reuses (and restarts, when needed) the existing audit;
    /// a moved tip needs a fresh `reviewer_id` so the next audit has fresh
    /// context.
    pub async fn audit_dispatch(
        &self,
        worker_id: &str,
        reviewer_id: &str,
        model: Option<String>,
        reasoning_effort: Option<String>,
        brief: Option<String>,
    ) -> Result<(WorkerRecord, bool), String> {
        self.audit_dispatch_with_tier(
            worker_id,
            reviewer_id,
            None,
            model,
            reasoning_effort,
            brief,
        )
        .await
    }

    /// Dispatch an audit on an optional ladder tier (default `high`). The
    /// resolved model and tier are stored before the worker starts.
    pub async fn audit_dispatch_with_tier(
        &self,
        worker_id: &str,
        reviewer_id: &str,
        tier: Option<&str>,
        model: Option<String>,
        reasoning_effort: Option<String>,
        brief: Option<String>,
    ) -> Result<(WorkerRecord, bool), String> {
        Box::pin(self.audit_dispatch_from(AuditDispatch {
            worker_id,
            reviewer_id,
            tier,
            model,
            reasoning_effort,
            brief,
            fresh: false,
            sender: MessageSender::Lead,
        }))
        .await
        .map(|outcome| (outcome.record, outcome.reused))
    }

    /// [`Self::audit_dispatch_with_tier`] with its caller's identity. Like an
    /// implementation dispatch, an audit from the attached external lead
    /// (Claude Code) on a tier that runs as a Claude Code agent, with no
    /// explicit model, runs as the lead's own read-only agent (plan
    /// c0387e12): its checkout is prepared as today, no Mnemo session
    /// starts, and the dispatch answer carries the `claude_agent` block with
    /// the read-only [`super::record::AUDIT_SUBAGENT_TYPE`]. Such an audit always runs on
    /// this computer, where that agent definition and the unchanged-checkout
    /// check at its end apply.
    pub(super) async fn audit_dispatch_from(
        &self,
        request: AuditDispatch<'_>,
    ) -> Result<AuditDispatchOutcome, String> {
        let AuditDispatch {
            worker_id,
            reviewer_id,
            tier,
            model,
            reasoning_effort,
            brief,
            fresh,
            sender,
        } = request;
        let _guard = self.merge_lock.lock().await;
        validate_worker_id(reviewer_id)?;
        if let Some(effort) = reasoning_effort.as_deref() {
            if !matches!(effort, "max" | "high" | "medium" | "low" | "minimal" | "none") {
                return Err(format!(
                    "reasoning_effort '{effort}' is not one of max/high/medium/low/minimal/none"
                ));
            }
        }
        let target = self.worker(worker_id).await?;
        if target.kind != "implementation" {
            return Err(format!(
                "worker '{worker_id}' is not an implementation worker; only implementation work is audited"
            ));
        }
        if matches!(target.status, WorkerStatus::Merged | WorkerStatus::Merging) {
            return Err("a merged worker no longer needs an audit; its review already landed".to_string());
        }
        if self.worker_is_busy(worker_id).await {
            return Err("the implementation worker must be idle before audit dispatch".to_string());
        }
        if target.remote.is_some() {
            // The audit must inspect the branch as the hub shadow has it, not
            // whatever the shadow held at the last check.
            self.sync_remote(worker_id).await?;
        }
        let tip = self.worker_tip(&target).await?;
        // Reuse semantics: the same reviewer may be retried for the same
        // worker at the same tip; a moved tip needs a fresh reviewer id so
        // the stale audit cannot be relinked at the new tip.
        {
            let existing = {
                let records = self.records.lock().await;
                records
                    .iter()
                    .find(|worker| worker.id == reviewer_id)
                    .cloned()
            };
            if let Some(existing) = existing {
                if existing.kind != "audit" {
                    return Err(format!(
                        "worker '{reviewer_id}' already exists as an implementation worker; choose a different reviewer_id"
                    ));
                }
                if existing.audit_target.as_deref() != Some(worker_id) {
                    return Err(format!(
                        "audit worker '{reviewer_id}' already reviews another implementation worker; choose a different reviewer_id"
                    ));
                }
                if existing.audit_tip.as_deref() != Some(tip.as_str()) {
                    return Err(format!(
                        "audit worker '{reviewer_id}' inspected an older tip of worker '{worker_id}'; the fix commit moved the tip — dispatch a fresh audit with a new reviewer_id"
                    ));
                }
                // An audit that ended without a usable report (failed, or
                // broke its read-only checkout) is never restarted under its
                // id: a fresh audit needs a new reviewer_id. A delivered one
                // is returned as it is, so a timed-out dispatch may retry.
                if audit_ended_unusable(&existing) {
                    return Err(audit_finished_error(&existing));
                }
                self.validate_model(&existing.model, &existing.reasoning_effort)?;
                if !existing.brief_sent
                    && !self.live.lock().await.contains_key(reviewer_id)
                    && matches!(
                        existing.status,
                        WorkerStatus::Dispatching | WorkerStatus::Failed | WorkerStatus::Interrupted
                    )
                {
                    if !existing.worktree.is_dir() {
                        return Err(format!(
                            "audit worker '{reviewer_id}' has no recoverable worktree"
                        ));
                    }
                    let continuation = reuse_continuation(&existing);
                    let worker = self.start_worker(existing).await?;
                    return Ok(AuditDispatchOutcome {
                        record: worker,
                        reused: true,
                        continuation,
                    });
                }
                return Ok(AuditDispatchOutcome {
                    continuation: reuse_continuation(&existing),
                    record: existing,
                    reused: true,
                });
            }
        }
        let requested_tier = tier.unwrap_or("high");
        if self.tier_ladder().get(requested_tier).is_none() {
            return Err(format!(
                "unknown tier '{requested_tier}'; expected one of: {}",
                tier_ids(&self.tier_ladder()).join(", ")
            ));
        }
        // The tier's Claude Code agent, when the audit runs as one: decided
        // on the tier the lead asked for, before any fold-down, as an
        // implementation dispatch decides it.
        let agent = (sender == MessageSender::ExternalLead
            && model.is_none()
            && self.external_lead_attached())
        .then(|| self.claude_agent_rung(Some(requested_tier)))
        .flatten();
        let (model, resolved_tier) = if agent.is_some() {
            // The record keeps the tier's Mnemo model, if it has one, for a
            // later hand-back; the audit itself runs on the agent.
            match self.lead_choice_with_tier(Some(requested_tier), None) {
                Ok((model, _)) => (model, Some(requested_tier.to_string())),
                Err(_) => (None, Some(requested_tier.to_string())),
            }
        } else if model.is_none() && self.tiered_models().is_empty() {
            (
                self.lead_model_choice(None, None)?,
                Some(requested_tier.to_string()),
            )
        } else {
            self.lead_choice_with_tier(Some(requested_tier), model)?
        };
        let resolved_tier = resolved_tier.or_else(|| Some(requested_tier.to_string()));
        let reasoning_effort = reasoning_effort.or_else(|| {
            resolved_tier.as_deref().and_then(|tier| {
                self.tier_ladder()
                    .get(tier)
                    .and_then(|rung| rung.effort.clone())
            })
        });
        // Without a named model an effort cannot be applied to a session; it
        // stays in the audit brief as the depth the lead asked for.
        let depth_hint = reasoning_effort.clone();
        let reasoning_effort = reasoning_effort.filter(|_| model.is_some());
        self.validate_model(&model, &reasoning_effort)?;
        let branch = agent_branch(reviewer_id);
        if self
            .records
            .lock()
            .await
            .iter()
            .any(|worker| worker.branch == branch)
        {
            return Err(format!("reviewer ID prefix collides with an existing {branch}"));
        }
        // The audit reviews a plan step's change: the implementation
        // worker's board plan is its context, alongside the lead's intent
        // and the target diff.
        let plan_id = target.plan_id.clone().ok_or_else(|| {
            format!(
                "worker '{worker_id}' was not dispatched on a board plan; audits review a plan step's change, so only workers dispatched with plan_id and step can be audited"
            )
        })?;
        let audit_reader = if agent.is_some() {
            AuditReader::ClaudeAgent
        } else {
            AuditReader::MnemoModel
        };
        // A follow-up is the default (plan cda8cd3c): continue this worker's
        // newest usable earlier audit instead of re-reading the whole plan and
        // diff, so that audit's own findings are checked one by one. `fresh`
        // opts out, and anything a continuation needs and its record does not
        // have starts a blank audit instead.
        let (candidate, earlier_audits) = if fresh {
            (None, false)
        } else {
            let records = self.records.lock().await;
            (
                previous_usable_audit(&records, worker_id, &tip),
                records.iter().any(|record| {
                    record.kind == "audit" && record.audit_target.as_deref() == Some(worker_id)
                }),
            )
        };
        // The transcript floor of a continued Claude Code audit agent: set only
        // when this audit continues the earlier audit's own agent.
        let mut continued_agent: Option<ContinuedAgent> = None;
        let (previous, earlier_report, blank_reason) = match candidate {
            Some(previous) if agent.is_some() => match self.continuable_audit_agent(&previous) {
                Err(reason) => (None, String::new(), reason),
                Ok(continued) => {
                    let report = self.audit_report_text(&previous).await;
                    if report.trim().is_empty() {
                        (
                            None,
                            String::new(),
                            "the earlier audit's report is not available".to_string(),
                        )
                    } else {
                        continued_agent = Some(continued);
                        (Some(previous), report, String::new())
                    }
                }
            },
            Some(previous)
                if previous.claude_agent.is_some() || previous.claude_agent_id.is_some() =>
            {
                (
                    None,
                    String::new(),
                    "the earlier audit ran as a Claude Code agent, which a Mnemo audit session cannot continue"
                        .to_string(),
                )
            }
            Some(previous) if previous.transcript.messages.is_empty() => (
                None,
                String::new(),
                "the earlier audit's transcript was not saved, so its context cannot be continued"
                    .to_string(),
            ),
            Some(previous) => {
                // The report is where the ledger keeps it: `report` for an
                // agent audit, the audit's last team message for a Mnemo one.
                // Team messages do not survive a restart, so a Mnemo follow-up
                // whose report is gone points at the seeded transcript, which
                // still holds the report's `message_parent` call; an agent
                // audit cannot read a transcript that way and starts blank.
                let report = self.audit_report_text(&previous).await;
                if report.trim().is_empty() && audit_reader == AuditReader::ClaudeAgent {
                    (
                        None,
                        String::new(),
                        "the earlier audit's report is not available".to_string(),
                    )
                } else {
                    (Some(previous), report, String::new())
                }
            }
            None if fresh => (
                None,
                String::new(),
                "a blank audit was requested (fresh: true)".to_string(),
            ),
            None if !earlier_audits => (
                None,
                String::new(),
                "this worker has no earlier audit".to_string(),
            ),
            None => (
                None,
                String::new(),
                "no earlier audit of this worker can be continued (each never reported, failed its read-only check, or inspected this same tip)".to_string(),
            ),
        };
        let audit_brief = match &previous {
            Some(previous) => {
                follow_up_audit_brief_text(
                    &*self.git,
                    &self.workspace_root,
                    &target,
                    previous,
                    &earlier_report,
                    &tip,
                    &plan_id,
                    brief.as_deref(),
                    depth_hint.as_deref(),
                    audit_reader,
                )
                .await?
            }
            None => {
                let plan_doc = self.plan_document(&plan_id)?;
                audit_brief_text(
                    &*self.git,
                    &self.workspace_root,
                    &target,
                    &tip,
                    &plan_id,
                    &plan_doc,
                    brief.as_deref(),
                    depth_hint.as_deref(),
                    audit_reader,
                )
                .await?
            }
        };
        // Audits follow the same placement as implementation workers; only
        // the local computer counts against its own slots.
        let placement = if agent.is_some() {
            Placement::Local
        } else {
            Box::pin(self.place_worker(PlacementRequest {
                pinned: None,
                claude_agent: false,
            }))
            .await?
        };
        if matches!(placement, Placement::Local) {
            let active = self.active_workers_for_slots().await;
            let slots = self.persistence.slots.load(Ordering::SeqCst);
            if active >= slots {
                return Err(format!("all {slots} worker slots are busy"));
            }
        }
        if agent.is_some() {
            // The same launch rules as an agent implementation worker: one
            // waiting for its agent at a time, and the agent cap. A continued
            // agent is not launched, so no WorktreeCreate claim can mistake it
            // for a waiting worker's launch: only the cap applies.
            if let Some(refusal) = self
                .agent_launch_refusal_for(None, continued_agent.is_some())
                .await
            {
                return Err(refusal);
            }
        }
        // The audit worktree checks out the audited branch itself so the
        // reviewer reads the exact tree it is auditing.
        let _checkout_pool_guard = self.checkout_pool_lock.lock().await;
        self.release_idle_checkouts().await;
        let held = self.held_checkouts().await;
        let (worktree, branch_created) = provision_agent_checkout(
            &*self.git,
            self.workspace_root.clone(),
            reviewer_id.to_string(),
            target.branch.clone(),
            held,
        )
        .await
        .map_err(|err| format!("could not provision the audit worktree: {err}"))?;
        let base_tip = phase3::tip(&*self.git, &worktree).await?;
        // The audit must read exactly the tip it is recorded against: the
        // unchanged-checkout check at its end compares HEAD with that tip.
        if base_tip != tip {
            let rollback = rollback_agent_checkout(
                &*self.git,
                self.workspace_root.clone(),
                reviewer_id.to_string(),
                worktree.clone(),
                base_tip.clone(),
            )
            .await;
            let kept = match rollback {
                Ok(()) => String::new(),
                Err(error) => format!("; its checkout {} is kept: {error}", worktree.display()),
            };
            return Err(format!(
                "the audit checkout came up at {base_tip}, not at worker '{worker_id}''s tip {tip}; retry the audit dispatch{kept}"
            ));
        }
        let millis = phase3::now_ms();
        let mut record = WorkerRecord {
            id: reviewer_id.to_string(),
            inbox: Vec::new(),
            name: format!("Audit {}", agent_short_id(reviewer_id)),
            brief: audit_brief,
            model,
            model_id: None,
            branch: branch_created,
            worktree,
            remote: None,
            status: WorkerStatus::Dispatching,
            generation: 0,
            // A continued audit starts from the earlier audit's saved
            // transcript: the new session resumes that conversation and the
            // follow-up brief becomes its next task (plan cda8cd3c).
            transcript: previous
                .as_ref()
                .map(|previous| Arc::new((*previous.transcript).clone()))
                .unwrap_or_default(),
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
            review_risk: "standard".to_string(),
            kind: "audit".to_string(),
            audit_target: Some(worker_id.to_string()),
            audit_tip: Some(tip),
            audit_previous: previous.as_ref().map(|previous| previous.id.clone()),
            report_delivered: false,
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
            base_commit: None,
            report: None,
            reasoning_effort,
            review_rounds: 0,
            review_turns: None,
            fix_rounds: 0,
            audits: 0,
            session_searches: 0,
            models_used: Vec::new(),
            findings: Vec::new(),
            review: None,
            fixer_finding_id: None,
            merge: None,
            error: None,
            tool_errors: Vec::new(),
            opening_prompt: None,
            plan_id: None,
            plan_step: None,
            tier: resolved_tier,
            routing: None,
            reroutes: Vec::new(),
            spec_warnings: Vec::new(),
            audit_violation: None,
        };
        if let (Some(continued), Some(agent)) = (continued_agent.as_ref(), agent.as_ref()) {
            continued.bind(&mut record, agent);
        }
        // The checkout stays reserved until the audit record is stored, which
        // is what names it to the reconciler.
        let mut reserved: Option<(String, String)> = None;
        if let Placement::Node(choice) = &placement {
            // The audit reads the exact audited tree, so its node checkout is
            // prepared at the audit's own base tip.
            reserved = Some((choice.node_id.clone(), record.branch.clone()));
            if let Err(error) =
                Box::pin(self.prepare_remote_checkout(&mut record, choice, &base_tip, true, None)).await
            {
                eprintln!(
                    "team: could not place audit {} on host '{}': {error}; running it locally",
                    record.id, choice.name
                );
                // The audit stays on this computer after all: it needs one of
                // this computer's slots, as it would without a host.
                let active = self.active_workers_for_slots().await;
                let slots = self.persistence.slots.load(Ordering::SeqCst);
                if active >= slots {
                    self.remote
                        .release_reservation(&choice.node_id, &record.branch);
                    return Err(format!("all {slots} worker slots are busy"));
                }
            }
        }
        let started = self
            .start_audit_worker(record, base_tip, agent, continued_agent.is_some())
            .await;
        if let Some((node_id, branch)) = reserved {
            self.remote.release_reservation(&node_id, &branch);
        }
        let audit = started?;
        // One audit per audit worker: retrying the same reviewer at the same
        // tip reuses its record, so it is not a new round.
        self.update_worker(worker_id, |worker| worker.audits += 1)
            .await;
        self.persist().await?;
        let continuation = match previous {
            Some(previous) => AuditContinuation::Continued(previous.id),
            None => AuditContinuation::Fresh(blank_reason),
        };
        Ok(AuditDispatchOutcome {
            record: audit,
            reused: false,
            continuation,
        })
    }

    /// The report text an earlier audit delivered, where the ledger keeps it:
    /// `WorkerRecord.report` for a Claude Code agent audit, and the audit's
    /// last `<id> reports:` team message for a Mnemo-model one, whose report
    /// the pump records as a team message and only marks `report_delivered`.
    /// Team messages are per-run, so after a restart this is empty; the caller
    /// then points a Mnemo follow-up at the seeded transcript instead.
    async fn audit_report_text(&self, audit: &WorkerRecord) -> String {
        if let Some(report) = audit.report.as_deref().filter(|text| !text.trim().is_empty()) {
            return report.to_string();
        }
        self.messages
            .lock()
            .await
            .iter()
            .rev()
            .find(|message| message.worker_id == audit.id)
            .map(|message| message.text.clone())
            .unwrap_or_default()
    }

    /// Why a Claude Code audit agent that just ended may not be used, if it
    /// may not (plan c0387e12): its read-only checkout must be exactly as
    /// dispatched, with no changed or new file (`git status --porcelain`
    /// empty) and HEAD still at the audited tip. A Mnemo audit, an
    /// implementation worker, and an audit with no checkout give `None`.
    pub(super) async fn audit_checkout_violation(&self, record: &WorkerRecord) -> Option<String> {
        if record.kind != "audit"
            || record.claude_agent.is_none()
            || record.remote.is_some()
            || record.worktree.as_os_str().is_empty()
        {
            return None;
        }
        let tip = record.audit_tip.as_deref().unwrap_or_default();
        let checkout = record.worktree.display();
        let status = match self.git.status(&record.worktree, Untracked::Normal).await {
            Ok(status) => status,
            Err(error) => {
                return Some(format!(
                    "the audit agent's checkout {checkout} could not be verified as unchanged ({error}); its findings are not used"
                ));
            }
        };
        if !status.is_empty() {
            let listed: Vec<String> = status.iter().take(5).map(StatusEntry::line).collect();
            return Some(format!(
                "the audit agent changed its read-only checkout {checkout} ({}); a read-only audit must leave it unchanged, so its findings are not used",
                listed.join("; ")
            ));
        }
        match phase3::tip(&*self.git, &record.worktree).await {
            Ok(head) if head == tip => None,
            Ok(head) => Some(format!(
                "the audit agent moved its read-only checkout {checkout} from the audited tip {tip} to {head}; a read-only audit must leave it unchanged, so its findings are not used"
            )),
            Err(error) => Some(format!(
                "the audit agent's checkout {checkout} could not be verified as unchanged ({error}); its findings are not used"
            )),
        }
    }

    /// The agent worker whose live launch token `prompt` carries, and whether
    /// it is an audit: `None` for no live token. It only looks; the agent
    /// gate spends the token afterwards.
    pub async fn launch_token_owner(&self, prompt: &str) -> Option<(String, bool)> {
        self.records
            .lock()
            .await
            .iter()
            .filter(|worker| {
                worker.claude_agent.is_some()
                    && matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing)
            })
            .find(|worker| {
                worker
                    .launch_token
                    .as_deref()
                    .is_some_and(|token| !token.is_empty() && prompt.contains(token))
            })
            .map(|worker| (worker.id.clone(), worker.kind == "audit"))
    }

    /// Record that the agent gate auto-approved `audit_id`'s launch as the
    /// read-only audit agent, now: for [`AUDIT_LAUNCH_APPROVAL`] the
    /// WorktreeCreate claim may hand that launch the audit's checkout.
    pub fn arm_audit_launch(&self, audit_id: &str) {
        self.audit_launches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(audit_id.to_string(), std::time::Instant::now());
    }

    /// [`Self::arm_audit_launch`], only while `audit_id` still waits for its
    /// agent: decided under the records lock, which the WorktreeCreate claim
    /// holds while it registers the agent and spends the launch token, so a
    /// second launch with the same prompt cannot be approved after the
    /// first one's claim. Whether it armed.
    pub async fn arm_audit_launch_if_waiting(&self, audit_id: &str) -> bool {
        let records = self.records.lock().await;
        let waiting = records
            .iter()
            .any(|worker| worker.id == audit_id && super::agent_watch::waits_for_local_agent(worker));
        if waiting {
            self.arm_audit_launch(audit_id);
        }
        waiting
    }

    /// Drop `audit_id`'s launch approval: the audit no longer waits for its
    /// agent (stopped, registered, finished or resumed).
    pub(super) fn disarm_audit_launch(&self, audit_id: &str) {
        self.audit_launches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(audit_id);
    }

    /// The audit whose launch approval is still fresh, if any; expired
    /// approvals are dropped on the way.
    pub fn armed_audit_launch(&self) -> Option<String> {
        let mut armed = self.audit_launches.lock().unwrap_or_else(|e| e.into_inner());
        armed.retain(|_, at| at.elapsed() < AUDIT_LAUNCH_APPROVAL);
        armed.keys().next().cloned()
    }

    /// Use up `audit_id`'s launch approval: whether a fresh one was there.
    pub(super) fn take_audit_launch(&self, audit_id: &str) -> bool {
        self.audit_launches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(audit_id)
            .is_some_and(|at| at.elapsed() < AUDIT_LAUNCH_APPROVAL)
    }

    /// Whether `worker_id` is an audit worker.
    pub async fn is_audit_worker(&self, worker_id: &str) -> bool {
        self.records
            .lock()
            .await
            .iter()
            .any(|worker| worker.id == worker_id && worker.kind == "audit")
    }

    /// Provision and start one audit worker record (the audit counterpart of
    /// [`TeamRuntime::provision_worker`]).
    ///
    /// With `agent` the audit is handed to the lead's own read-only Claude
    /// Code agent instead of a Mnemo session.
    ///
    /// With `continued` the record already carries the earlier audit's agent
    /// ([`ContinuedAgent::bind`]): no launch is prepared, and the watcher
    /// follows that agent's transcript past the record's run floor.
    async fn start_audit_worker(
        &self,
        record: WorkerRecord,
        base_tip: String,
        agent: Option<ClaudeAgentDispatch>,
        continued: bool,
    ) -> Result<WorkerRecord, String> {
        let id = record.id.clone();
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
                        "{err}; audit worker '{id}' retains its checkout because rollback was refused: {rollback}"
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
        match agent {
            Some(_) if continued => {
                // The run starts now, at the record's floor: only what the
                // agent writes past it counts for this audit, and its silence
                // counts from now, not from the earlier audit's last write.
                if let Some(floor) = record.claude_agent_run_floor {
                    self.agent_watch.forget(&id);
                    self.agent_watch
                        .note_run_start_at(&record, phase3::now_ms(), floor);
                }
                self.ensure_agent_watch().await;
                Ok(record)
            }
            Some(agent) => self.start_agent_worker(record, agent).await,
            None => self.start_worker(record).await,
        }
    }

    /// Whether this audit, running as a Claude Code agent, can continue the
    /// earlier audit `previous` with that audit's own agent (plan cda8cd3c
    /// decision 5): `previous` must have run as a local agent whose
    /// transcript is still there. The transcript's end now is the new
    /// audit's run floor, so the earlier audit's report, already in that
    /// transcript, can never finish the new one. `Err` names why a blank
    /// audit runs instead.
    fn continuable_audit_agent(&self, previous: &WorkerRecord) -> Result<ContinuedAgent, String> {
        let Some(agent_id) = previous.claude_agent_id.clone() else {
            return Err(
                "the earlier audit ran as a Mnemo audit session, which a Claude Code agent cannot continue"
                    .to_string(),
            );
        };
        if previous.remote.is_some() {
            return Err(
                "the earlier audit agent ran on a host, where Mnemo cannot follow a continuation"
                    .to_string(),
            );
        }
        let transcript = previous
            .claude_agent_transcript
            .clone()
            .or_else(|| super::agent_watch::find_transcript(&self.agent_watch, &agent_id, None).path);
        let length = transcript
            .as_deref()
            .and_then(|path| std::fs::metadata(path).ok())
            .filter(std::fs::Metadata::is_file)
            .map(|meta| meta.len());
        let (Some(transcript), Some(length)) = (transcript, length) else {
            return Err(format!(
                "the earlier audit agent {agent_id}'s transcript is missing, so that agent cannot be continued"
            ));
        };
        Ok(ContinuedAgent {
            agent_id,
            model: previous.claude_agent.clone(),
            transcript,
            floor: length.max(previous.claude_agent_closed_at.unwrap_or(0)),
        })
    }

    /// Close an audit whose verdict is used (plan aa4903ac): end its session
    /// the way `team_stop` does (its slot frees), give back its read-only
    /// pool checkout, and leave it `Stopped` with its report, findings and
    /// routing kept for history. No lead notice: the lead caused it.
    ///
    /// Takes the merge lock, so a trigger (review, merge, stop) calls it
    /// after its own change is persisted and its guard released. A missing,
    /// non-audit or already-closed record is a no-op, and a failure is only
    /// logged: it never fails the review or merge that triggered it.
    pub(super) async fn close_used_audit(&self, audit_id: &str) {
        let _guard = self.merge_lock.lock().await;
        self.close_used_audit_locked(audit_id).await;
    }

    /// Close the audits of `target_id` once the target is merged, stopped or
    /// deleted: a reported audit always, an unreported one only when
    /// `include_unreported` (a deleted target can no longer be adjudicated).
    /// Takes the merge lock, like [`TeamRuntime::close_used_audit`].
    pub(super) async fn close_audits_of(&self, target_id: &str, include_unreported: bool) {
        let _guard = self.merge_lock.lock().await;
        self.close_audits_of_locked(target_id, include_unreported).await;
    }

    /// [`TeamRuntime::close_audits_of`] for a caller already holding the
    /// merge lock.
    pub(super) async fn close_audits_of_locked(&self, target_id: &str, include_unreported: bool) {
        let audits: Vec<String> = self
            .records
            .lock()
            .await
            .iter()
            .filter(|record| {
                record.kind == "audit"
                    && record.audit_target.as_deref() == Some(target_id)
                    && (include_unreported || audit_finished(record))
            })
            .map(|record| record.id.clone())
            .collect();
        for audit_id in audits {
            self.close_used_audit_locked(&audit_id).await;
        }
    }

    /// [`TeamRuntime::close_used_audit`] for a caller already holding the
    /// merge lock. Lock order: the merge lock, then the checkout pool lock,
    /// as audit dispatch takes them.
    async fn close_used_audit_locked(&self, audit_id: &str) {
        let Ok(audit) = self.worker(audit_id).await else {
            return;
        };
        if audit.kind != "audit"
            || matches!(
                audit.status,
                WorkerStatus::Cancelled | WorkerStatus::Merged | WorkerStatus::Merging
            )
        {
            return;
        }
        let live = self.live.lock().await.contains_key(audit_id);
        let holds_pool = is_pool_checkout(&audit.worktree);
        if audit.status == WorkerStatus::Stopped && !live && !holds_pool {
            return;
        }
        if audit.status != WorkerStatus::Stopped || live {
            if let Err(error) = self.stop_inner(audit_id).await {
                eprintln!("team: could not close the used audit {audit_id}: {error}");
                self.signal_board_changed();
                return;
            }
        }
        if holds_pool {
            self.release_audit_checkout(audit_id, audit.worktree, audit.branch)
                .await;
        }
        self.signal_board_changed();
    }

    /// Give back a closed audit's pool checkout the way a merge releases a
    /// pool: it is read-only, so there is nothing to keep. A released pool is
    /// followed by the idle-pool trim — AFTER the checkout pool lock guard is
    /// dropped, because the trim takes that lock itself.
    async fn release_audit_checkout(&self, audit_id: &str, checkout: PathBuf, branch: String) {
        let released = {
            let _checkout_pool_guard = self.checkout_pool_lock.lock().await;
            if self.live.lock().await.contains_key(audit_id) {
                return;
            }
            match release_pool_checkout(&*self.git, self.workspace_root.clone(), checkout.clone(), branch).await
            {
                Ok(()) => {
                    self.update_worker(audit_id, |worker| worker.worktree = PathBuf::new())
                        .await;
                    if let Err(error) = self.persist().await {
                        eprintln!("team: could not save the closed audit {audit_id}: {error}");
                    }
                    true
                }
                Err(error) => {
                    eprintln!(
                        "team: kept the pool checkout {} of the closed audit {audit_id}: {error}",
                        checkout.display()
                    );
                    false
                }
            }
        };
        if released {
            self.trim_idle_pools().await;
        }
    }
}

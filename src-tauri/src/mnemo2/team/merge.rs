// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The merge and revert path: the merge gate, the merge and the revert under
//! the merge lock, the lead's branch and worktree cleanups with their retries,
//! and the board notices a merge or a revert posts back to the plan.

use mnemo::project::git_seam::{Git, GitError, GitResult, MergeOutcome, Untracked};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use mnemo::app::openspec::schema::OpenSpecConfig;
use mnemo::app::openspec::{ownership, signals, DeclaredSpecEdit};
use mnemo::app::plan_board::{CloseOutcome, PlanBoard, NO_DURABLE_RECORD_NUDGE};
use mnemo::app::team_ledger::TeamLedger;
use mnemo::app::worktrees::{
    agent_branch, current_branch, ensure_pool_checkout_registered, release_pool_checkout,
    remove_agent_worktree,
};

use crate::mnemo2::dispatch_routing::DispatchRoutingRow;
use crate::mnemo2::ledger::{self, RecordsLedger};
use crate::mnemo2::phase3::{self, MergeRecord};
use crate::mnemo2::workbench::keep_worker_screenshots;

use super::audit::validate_audit_linkage;
use super::deletion::{
    CheckoutKind, branch_exists, checkout_is_registered, remove_leftover_checkout,
    validated_checkout, worker_checkout,
};
use super::external_lead::EXTERNAL_LEAD_MEMORY_REMINDER;
use super::nudge::nudge_ignored_row;
use super::record::{validate_worker_id, WorkerRecord, WorkerStatus};
use super::routing::{logs_label, logs_routing, outcome_row};
use super::{now_key, project_relative, unix_ms, TeamRuntime};

/// The refusal a merge of an audit worker gets, in any state.
const AUDIT_NEVER_MERGED: &str = "an audit worker is a read-only reviewer and is never merged; adjudicate it on its implementation worker's review";

/// Whether a record's branch is exactly the one its id names, so Git
/// cleanup can never touch a branch the worker does not own.
pub(super) fn owns_its_branch(record: &WorkerRecord) -> bool {
    !record.id.is_empty()
        && record
            .id
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
        && record.branch == agent_branch(&record.id)
}

/// The merged worker that landed this record's plan step, when the ledger
/// knows one: another implementation record on the same plan step was
/// merged and never reverted, so the step's work reached the lead branch
/// through that worker's commits — typically a replay worker that
/// re-applied this record's conflicted step by hand. Git cannot prove the
/// two commits are the same work; the ledger can. Purely informative: the
/// caller keeps counting this record's own unmerged commits.
pub(super) fn landing_worker_name(records: &[WorkerRecord], record: &WorkerRecord) -> Option<String> {
    let (plan_id, plan_step) = (record.plan_id.as_deref()?, record.plan_step?);
    records
        .iter()
        .find(|other| {
            other.id != record.id
                && other.kind == "implementation"
                && other.plan_id.as_deref() == Some(plan_id)
                && other.plan_step == Some(plan_step)
                && ledger::merged(other)
        })
        .map(|other| other.name.clone())
}

/// The durable error prefix a failed `git branch -d` leaves on a merged
/// worker: the merge landed and only the branch cleanup is outstanding.
const BRANCH_CLEANUP_ERROR: &str = "merged, but branch cleanup needs attention";

/// The durable notes a failed checkout removal leaves on a merged worker.
/// `merge_locked` writes the first, `recover_worker` the second; both are
/// retried by `retry_checkout_cleanups_locked`.
pub(super) const WORKTREE_CLEANUP_ERROR: &str = "merged, but worktree cleanup needs attention";

pub(super) const RECOVERED_WORKTREE_CLEANUP_ERROR: &str =
    "merge recovered, but worktree cleanup needs attention";

/// Whether an error is one of the checkout-cleanup notes above.
fn is_worktree_cleanup_error(error: &str) -> bool {
    error.starts_with(WORKTREE_CLEANUP_ERROR)
        || error.starts_with(RECOVERED_WORKTREE_CLEANUP_ERROR)
}

pub(super) async fn cleanup_agent_worktree(
    git: &dyn Git,
    root: &Path,
    worker: &WorkerRecord,
    other_worktrees: &[PathBuf],
    state_dir: &Path,
) -> Result<(), String> {
    validate_worker_id(&worker.id)?;
    let worktree = match worker_checkout(root, worker) {
        Some(CheckoutKind::Pool(_)) => {
            return match validated_checkout(root, worker, other_worktrees)? {
                Some(CheckoutKind::Pool(canonical)) => {
                    // Keep the screenshots before the checkout goes back to the
                    // pool: the next dispatch's clean would otherwise wipe them.
                    keep_worker_screenshots(git, &worker.id, &canonical, state_dir).await;
                    release_pool_checkout(git, root.to_path_buf(), canonical, worker.branch.clone())
                        .await
                }
                Some(CheckoutKind::Legacy(_)) => unreachable!("pool record changed kind"),
                None => Ok(()),
            };
        }
        Some(CheckoutKind::Legacy(worktree)) => worktree,
        None => return Ok(()),
    };
    // The checkout is removed (or falls to the leftover path): keep the
    // screenshots first, so neither a removal nor a retry can lose them.
    keep_worker_screenshots(git, &worker.id, &worktree, state_dir).await;
    match std::fs::symlink_metadata(&worktree) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    }
    if !checkout_is_registered(git, root, &worktree).await? {
        return remove_leftover_checkout(root, worker).await;
    }
    if current_branch(git, &worktree).await? != agent_branch(&worker.id) {
        return Err("worker checkout is on an unexpected branch; checkout retained".to_string());
    }
    let mut last_error = String::new();
    for _ in 0..12 {
        phase3::require_clean(git, &worktree, "worker before worktree cleanup").await?;
        match remove_agent_worktree(git, root.to_path_buf(), worker.id.clone()).await {
            Ok(()) if !worktree.exists() => return Ok(()),
            Ok(()) => last_error = "Git deregistered the checkout but left its folder".to_string(),
            Err(_) if !worktree.exists() => return Ok(()),
            Err(err) => last_error = err,
        }
        if !checkout_is_registered(git, root, &worktree).await? {
            return remove_leftover_checkout(root, worker).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err(last_error)
}

/// Delete a merged worker's branch with Git's safe delete. `Ok(true)` when
/// the branch was deleted. `Ok(false)` when there is nothing for this worker
/// to delete: the branch is not the one its id names, or it is already gone.
/// `git branch -d` refuses a branch that is not fully merged into the
/// checked-out lead branch, or that a worktree still uses; that refusal comes
/// back as `Err` and the branch stays.
pub(super) async fn delete_merged_branch(
    git: &dyn Git,
    root: &Path,
    worker: &WorkerRecord,
) -> Result<bool, String> {
    if !owns_its_branch(worker) || !branch_exists(git, root, &worker.branch).await {
        return Ok(false);
    }
    git.branch_delete(root, &worker.branch, false).await?;
    Ok(true)
}

/// The model to attribute a worker's merge to. A session-free Claude Code
/// agent has no observed session model, so its agent model is the honest one.
fn merge_worker_model(worker: &WorkerRecord) -> Option<String> {
    worker
        .claude_agent
        .as_ref()
        .map(|model| format!("claude-code/{model}"))
        .or_else(|| worker.model_id.clone())
        .or_else(|| worker.model.clone())
}

pub(super) async fn merge_record_from_git(
    git: &dyn Git,
    root: &std::path::Path,
    worker: &WorkerRecord,
    commit: String,
    target: String,
) -> Result<MergeRecord, String> {
    let review = worker
        .review
        .as_ref()
        .ok_or_else(|| "the merge has no durable review record".to_string())?;
    let (files, additions, deletions) = phase3::merge_diff_stats(git, root, &commit).await?;
    Ok(MergeRecord {
        commit,
        worker_tip: review.tip.clone(),
        branch: worker.branch.clone(),
        target,
        checks: worker
            .checks
            .iter()
            .map(|check| check.name.clone())
            .collect(),
        review_summary: review.summary.clone(),
        review_risk: Some(worker.review_risk.clone()),
        review_evidence: review.evidence.clone(),
        files,
        additions,
        deletions,
        worker_model: merge_worker_model(worker),
        worker_tokens: worker.total_tokens,
        cost_micros: worker.total_cost_micros(),
        merged_at_ms: phase3::now_ms(),
        revert_commit: None,
    })
}

pub(super) async fn merge_conflicts_only(git: &dyn Git, root: &Path) -> Result<bool, String> {
    let status = git.status(root, Untracked::All).await?;
    let mut conflicts = false;
    for entry in &status {
        if !matches!(entry.code.as_str(), "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU") {
            return Ok(false);
        }
        conflicts = true;
    }
    Ok(conflicts)
}

/// One `## Progress` line for a merged task: step, worker, model, merge
/// commit, and the review summary when one was recorded. The full summary
/// stays here; the lead notice shortens it (see [`notice_review_line`]).
pub(super) fn merge_outcome_line(number: usize, worker: &WorkerRecord) -> String {
    let mut line = merge_done_line(number, worker);
    if let Some(summary) = recorded_review_summary(worker) {
        line.push_str(&format!("; review: {summary}"));
    }
    line
}

/// The step, worker, model and merge commit of a merged task — the part the
/// plan's `## Progress` line and the lead notice share. The model is the
/// observed session model or, for a Claude Code agent worker, its agent model.
fn merge_done_line(number: usize, worker: &WorkerRecord) -> String {
    let merge = worker.merge.as_ref();
    let model = merge
        .and_then(|m| m.worker_model.clone())
        .or_else(|| merge_worker_model(worker))
        .unwrap_or_else(|| "default model".to_string());
    let commit = merge.map_or("", |m| m.commit.as_str());
    let short: String = commit.chars().take(8).collect();
    format!(
        "step {number} merged: {} ({}) on {model}, merge commit {short}",
        worker.name, worker.id
    )
}

/// The review summary the merge recorded, trimmed, when one was written.
fn recorded_review_summary(worker: &WorkerRecord) -> Option<&str> {
    worker
        .merge
        .as_ref()
        .map(|merge| merge.review_summary.trim())
        .filter(|summary| !summary.is_empty())
}

/// How many characters of a review summary the lead notice shows. Claude
/// Code's Monitor tool cuts an event line at about 500 characters, so the
/// board outcome ahead of the review has to fit inside that.
const NOTICE_REVIEW_CHARS: usize = 160;

/// The lead notice's review line: the summary flattened onto one line and cut
/// to [`NOTICE_REVIEW_CHARS`] characters, ending in `…` when it was cut, so
/// the step and close lines ahead of it stay inside the ~500 characters a
/// Monitor event line shows. The plan's `## Progress` line keeps the full
/// summary through [`merge_outcome_line`].
fn notice_review_line(summary: &str) -> String {
    let flat = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let shown = if flat.chars().count() > NOTICE_REVIEW_CHARS {
        let mut cut: String = flat.chars().take(NOTICE_REVIEW_CHARS - 1).collect();
        cut.push('…');
        cut
    } else {
        flat
    };
    format!("Review: {shown}")
}

/// Enforce every source/evidence precondition while the merge lock is held.
///
/// `lane` re-decides lightness for this exact tip — the same decision the
/// review ran — so a light review can merge, while a tip that grew past the
/// light lane since the review needs the full evidence.
pub(super) fn validate_merge(
    worker: &WorkerRecord,
    tip: &str,
    records: &[WorkerRecord],
    lane: &phase3::ReviewLane,
    proof: &super::proving::MergeProof,
) -> Result<(), String> {
    validate_merge_pending(worker, tip, records, lane, proof, &[])
}

/// [`validate_merge`] for a merge that would wait for a check run in
/// progress: the checks named in `pending` are what that run records on
/// `tip`, so their missing or failed state is not (yet) a refusal. With an
/// empty `pending` this is exactly the merge gate.
pub(super) fn validate_merge_pending(
    worker: &WorkerRecord,
    tip: &str,
    records: &[WorkerRecord],
    lane: &phase3::ReviewLane,
    proof: &super::proving::MergeProof,
    pending: &[String],
) -> Result<(), String> {
    if proof.running {
        return Err(super::proving::proving_error(&worker.id));
    }
    if worker.status != WorkerStatus::InReview {
        return Err(format!("worker is {:?}, not in review", worker.status));
    }
    let review = worker
        .review
        .as_ref()
        .ok_or_else(|| "the current worker tip has not been reviewed".to_string())?;
    if review.tip != tip {
        return Err("the review is stale; review the current worker tip".to_string());
    }
    // A summary plus passing checks alone cannot merge: every review of the
    // merge-time tip must carry the structured evidence its lane requires.
    // Legacy reviews decoded without evidence fail here, so old records need
    // a fresh review.
    let evidence = review.evidence.as_ref().ok_or_else(|| {
        "the review predates structured evidence; re-review the current worker tip with a complete evidence object"
            .to_string()
    })?;
    // High-risk merges additionally require a completed, fresh, read-only
    // audit linked to this exact tip plus a written lead adjudication. Any
    // fix commit moved the tip and made the previous audit stale — this gate
    // blocks the merge until a fresh audit ran at the new tip.
    let require_audit = worker.review_risk == "high";
    phase3::validate_review_evidence(evidence, require_audit, lane)?;
    validate_audit_linkage(records, evidence, &worker.id, tip)?;
    if let Some(finding) = worker
        .findings
        .iter()
        .find(|finding| finding.status == "open")
    {
        return Err(format!("finding '{}' is still open", finding.id));
    }
    phase3::validate_findings(&worker.findings)?;
    if worker.checks.is_empty() && pending.is_empty() {
        return Err("no checks have passed on the merge-time tip".to_string());
    }
    if let Some(check) = worker.checks.iter().find(|check| {
        (check.status != "passed" || check.tip != tip) && !pending.contains(&check.name)
    }) {
        return Err(format!(
            "check '{}' has not passed on the merge-time tip",
            check.name
        ));
    }
    // The regression test of a bug fix must be proven red at the exact tip
    // being merged: the proof is what shows the test reproduces the defect.
    // A resolved proof finding (wontfix with a written reason) waives it.
    if proof.regression_required && !proof.regression_proven && !proof.regression_waived {
        return Err(
            "the regression test has not been proven red at this tip; wait for the proof or run team_prove_regression"
                .to_string(),
        );
    }
    Ok(())
}

/// Merge the exact reviewed commit, never a mutable branch name that could
/// advance between validation and this Git invocation.
pub(super) async fn merge_tip(
    git: &dyn Git,
    root: &Path,
    tip: &str,
    message: &str,
) -> GitResult<MergeOutcome> {
    git.merge_no_ff(root, tip, message).await
}

/// `git merge-base --is-ancestor`: a git that could not run is an error, and
/// any other failure answers "no", as the exit-code check always did.
async fn is_ancestor_or_no(
    git: &dyn Git,
    root: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, String> {
    match git.is_ancestor(root, ancestor, descendant).await {
        Ok(answer) => Ok(answer),
        Err(error @ GitError::Spawn { .. }) => Err(error.into()),
        Err(_) => Ok(false),
    }
}

impl TeamRuntime {
    /// Merge one reviewed worker into the clean, idle, non-main lead branch.
    pub async fn merge(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        self.merge_as(worker_id, false).await
    }

    /// `by_lead` is true when the lead itself asked, from inside its turn.
    pub(super) async fn merge_as(&self, worker_id: &str, by_lead: bool) -> Result<WorkerRecord, String> {
        self.merge_with_reason(worker_id, by_lead, None).await
    }

    /// Merge with the lead's confirmation of a plan that declared no spec
    /// impact: `spec_impact_reason` is required once the merge-time behaviour
    /// signals find a change (plan 95b64c9b, decision D7).
    pub(super) async fn merge_with_reason(
        &self,
        worker_id: &str,
        by_lead: bool,
        spec_impact_reason: Option<&str>,
    ) -> Result<WorkerRecord, String> {
        // The review's linked audit gets the same on-demand finish as at
        // review time, before the merge lock is taken (plan 7f1db4c0).
        let linked_audit = self.worker(worker_id).await.ok().and_then(|worker| {
            worker
                .review?
                .evidence?
                .independent_reviewer_id
                .filter(|id| !id.trim().is_empty())
        });
        if let Some(audit_id) = linked_audit.as_deref() {
            self.finish_ended_audit_agent(audit_id).await;
        }
        // A resumed agent is followed before the merge gates (plan e9cc916d).
        self.resume_agent_run_if_active(worker_id).await;
        let worker = self
            .merge_locked(worker_id, by_lead, spec_impact_reason)
            .await?;
        // A reported audit of the merged worker has nothing left to do; an
        // unreported one keeps running (plan aa4903ac).
        self.close_audits_of(worker_id, false).await;
        self.after_merge(&worker).await;
        // The background mutation sweep of this merge, when configured: only
        // queued here, never waited for (plan a4cdac51).
        self.queue_mutation_sweep(&worker);
        self.signal_board_changed();
        // The finished sessions beyond the kept count go (plan a5029cc9);
        // every lock is released here, and a failure is only logged.
        self.prune_finished_sessions().await;
        Ok(worker)
    }

    async fn merge_locked(
        &self,
        worker_id: &str,
        by_lead: bool,
        spec_impact_reason: Option<&str>,
    ) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        self.proving_guard(worker_id)?;
        // An audit worker is a read-only reviewer: it is never mergeable in ANY
        // state, so this refusal comes before every other gate. A still-running
        // audit (or a differently-named lead branch) must not mask the reason.
        let worker = self.worker(worker_id).await?;
        if let Some(error) = self.unfinished_agent_refusal(&worker) {
            return Err(error);
        }
        if worker.kind == "audit" {
            return Err(AUDIT_NEVER_MERGED.to_string());
        }
        if !by_lead && self.lead_busy.load(Ordering::SeqCst) {
            return Err("the lead must be idle before merge".to_string());
        }
        if self.worker_is_busy(worker_id).await {
            return Err("the worker must be idle before merge".to_string());
        }
        let target = current_branch(&*self.git, &self.workspace_root).await
            .map_err(|err| format!("could not resolve the lead branch: {err}"))?;
        if target == "main" {
            return Err("Mnemo2 never merges a worker directly into main".to_string());
        }
        phase3::require_clean_lead(&*self.git, &self.workspace_root, "lead").await?;
        // The lead's own bookkeeping (plans, reviews, knowledge) never blocks
        // a merge: commit it before the merge commit so the merge carries it.
        // Never on main, which was refused above.
        phase3::commit_lead_bookkeeping(&*self.git, &self.workspace_root)
            .await
            .map_err(|err| format!("could not commit the lead's bookkeeping: {err}"))?;
        let pool = matches!(
            worker_checkout(&self.workspace_root, &worker),
            Some(CheckoutKind::Pool(_))
        );
        if pool {
            // This must precede require_clean/tip: an unregistered folder can
            // otherwise make those probes walk up and operate on the lead.
            ensure_pool_checkout_registered(
                &*self.git,
                self.workspace_root.clone(),
                worker.worktree.clone(),
            )
            .await?;
        }
        // A remote worker's commits live on its node: bring the hub shadow onto
        // the node tip before the clean check, the tip read and the merge, so all
        // three see the commit the node holds. Uncommitted changes on the node
        // mean the merge would carry less than the worker has, so they refuse it.
        if worker.remote.is_some() {
            let sync = self.sync_remote(worker_id).await?;
            if !sync.dirty.is_empty() {
                return Err(super::proving::dirty_remote_error(
                    worker_id,
                    worker.host_label(),
                    &sync.dirty,
                ));
            }
        }
        phase3::require_clean(&*self.git, &worker.worktree, "worker").await?;
        let tip = phase3::tip(&*self.git, &worker.worktree).await?;
        if pool {
            let on_branch = current_branch(&*self.git, &worker.worktree).await
                .is_ok_and(|branch| branch == worker.branch)
                && self
                    .git
                    .resolve(&worker.worktree, &format!("refs/heads/{}", worker.branch))
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|branch_tip| branch_tip == tip);
            if !on_branch {
                return Err(
                    "the worker checkout is not on its branch; refusing to merge".to_string()
                );
            }
        }
        // The same light decision the review ran decides which evidence the
        // merge-time tip requires: a light review merges, and a tip that grew
        // past the light lane since the review needs the full evidence.
        let lane = self.review_lane(&tip, &worker.review_risk).await?;
        let proof = self.proof_ctx().merge_inputs(&worker, &tip).await;
        let records = self.records.lock().await.clone();
        validate_merge(&worker, &tip, &records, &lane, &proof)?;
        // Every command this tip is checked with (the lead's, plus what the
        // branch's own checks.toml adds) must have passed on it.
        let required = self.check_list_at(&worker.worktree, &tip).await;
        if let Some(command) = super::check_run::first_unpassed(&required, &worker.checks, &tip) {
            return Err(format!(
                "check '{command}' has not passed on the merge-time tip; run team_run_checks"
            ));
        }
        // The spec-hygiene gate of plan 95b64c9b (decisions D4, D7 and D8):
        // spec files change only through plans, a no-spec-impact plan whose
        // diff changes behaviour needs a recorded reason, and files owned by
        // no capability are warned about. It only reads; a refusal leaves the
        // worker's status untouched.
        let hygiene = spec_hygiene(
            &*self.git,
            &self.workspace_root,
            self.board(),
            &worker,
            &tip,
            spec_impact_reason,
        )
        .await?;
        let previous = worker.clone();
        self.update_worker(worker_id, |worker| worker.status = WorkerStatus::Merging)
            .await;
        if let Err(err) = self.persist().await {
            self.update_worker(worker_id, |current| *current = previous.clone())
                .await;
            let _ = self.persist().await;
            return Err(err);
        }
        let message = format!("team: merge {} ({})", worker.name, worker.id);
        let failure = match merge_tip(&*self.git, &self.workspace_root, &tip, &message).await {
            Ok(MergeOutcome::Merged { .. }) => None,
            // The merge stopped on conflicts: the diagnostic names the files.
            Ok(MergeOutcome::Conflict { paths }) => Some(format!(
                "git merge --no-ff --no-edit {tip} -m {message} failed: merge conflict in {}",
                paths.join(", ")
            )),
            Err(err @ GitError::Spawn { .. }) => {
                self.update_worker(worker_id, |current| *current = previous.clone())
                    .await;
                let _ = self.persist().await;
                return Err(err.into());
            }
            Err(err) => Some(err.to_string()),
        };
        if let Some(diagnostic) = failure {
            let merge_head = self.git.merge_in_progress(&self.workspace_root).await?;
            if !merge_head {
                self.update_worker(worker_id, |current| {
                    *current = previous.clone();
                    current.error = Some(diagnostic.clone());
                })
                .await;
                self.persist().await?;
                return Err(diagnostic);
            }
            if let Err(err) = self.git.merge_abort(&self.workspace_root).await {
                let diagnostic = format!("{diagnostic}\n{err}");
                self.update_worker(worker_id, |current| {
                    current.error = Some(diagnostic.clone())
                })
                .await;
                let _ = self.persist().await;
                return Err(diagnostic);
            }
            if let Err(err) =
                phase3::require_clean_lead(&*self.git, &self.workspace_root, "lead after conflict").await
            {
                self.update_worker(worker_id, |current| current.error = Some(err.clone()))
                    .await;
                let _ = self.persist().await;
                return Err(err);
            }
            self.update_worker(worker_id, |worker| {
                worker.status = WorkerStatus::Conflict;
                worker.error = Some(diagnostic.clone());
                worker.review = None;
                worker.checks.clear();
                worker.fixer_finding_id = None;
            })
            .await;
            self.persist().await?;
            return Err(diagnostic);
        }
        let commit = phase3::tip(&*self.git, &self.workspace_root).await?;
        let record = merge_record_from_git(&*self.git, &self.workspace_root, &worker, commit, target).await?;
        // The merge landed: record what the gate accepted on the plan, so its
        // close turns the declarations and the confirmation into History and
        // a decision.
        let mut warnings = hygiene.warnings.clone();
        if let Some(plan_id) = worker.plan_id.as_deref() {
            if let Some(board) = self.board() {
                let step = worker.plan_step.map_or(1, |step| step + 1);
                for declared in &hygiene.declared {
                    if let Err(err) = board.record_declared_spec_edit(
                        plan_id,
                        step,
                        &declared.capability,
                        &declared.note,
                    ) {
                        warnings.push(format!(
                            "the spec edit declaration for '{}' could not be recorded: {err}",
                            declared.capability
                        ));
                    }
                }
                if let Some(decision) = hygiene.decision.as_deref() {
                    if let Err(err) = board.record_decision(plan_id, decision) {
                        warnings.push(format!(
                            "the no-spec-impact confirmation could not be recorded: {err}"
                        ));
                    }
                }
            }
        }
        self.update_worker(worker_id, |worker| {
            worker.status = WorkerStatus::Merged;
            worker.merge = Some(record);
            worker.error = None;
            worker.spec_warnings = warnings.clone();
            // A merged worker is finished: its host is no longer away from a
            // turn that would resume, so the away mark goes with the merge.
            // The rest of the remote record stays for history and display
            // (plan e8cb5112, step 2).
            if let Some(remote) = worker.remote.as_mut() {
                remote.offline_since_ms = None;
            }
        })
        .await;
        self.persist().await?;
        let live = self.live.lock().await.remove(worker_id);
        if let Some(mut live) = live {
            live.abort();
            if let Err(error) = self.close_session_for_cleanup(&live.session).await {
                live.cleanup_retry_only = true;
                self.live.lock().await.insert(worker_id.to_string(), live);
                self.update_worker(worker_id, |worker| {
                    // The Git merge landed, but keep the worker retryable:
                    // `team.merge` skips Merged records and would otherwise
                    // never retry session shutdown or checkout cleanup.
                    worker.status = WorkerStatus::InReview;
                    worker.merge = None;
                    worker.error = Some(format!(
                        "merge was committed, but cleanup needs attention; retry merge after closing the worker session: {error}"
                    ));
                })
                .await;
                self.persist().await?;
                return self.worker(worker_id).await;
            }
        }
        let pool = matches!(
            worker_checkout(&self.workspace_root, &worker),
            Some(CheckoutKind::Pool(_))
        );
        let other_worktrees = self.other_held_checkouts(&worker.id).await;
        match cleanup_agent_worktree(
            &*self.git,
            &self.workspace_root,
            &worker,
            &other_worktrees,
            self.state_dir(),
        )
        .await
        {
            Err(err) => {
                self.update_worker(worker_id, |worker| {
                    worker.error = Some(format!("{WORKTREE_CLEANUP_ERROR}: {err}"));
                })
                .await;
                self.persist().await?;
            }
            Ok(()) => {
                if pool {
                    self.update_worker(worker_id, |worker| {
                        worker.worktree = PathBuf::new();
                    })
                    .await;
                    self.persist().await?;
                    // The record no longer holds the pool: drop the free pools
                    // above the slot count (plan 2e15085a). The merge lock is
                    // held; the trim takes the checkout pool lock after it.
                    self.trim_idle_pools().await;
                }
                // The checkout no longer holds the branch. The
                // merge commit keeps the worker's tip as its second parent, so
                // deleting the branch loses no work.
                let shared = self
                    .records
                    .lock()
                    .await
                    .iter()
                    .any(|other| other.id != worker.id && other.branch == worker.branch);
                if !shared {
                    if let Err(err) = delete_merged_branch(&*self.git, &self.workspace_root, &worker).await {
                        self.update_worker(worker_id, |worker| {
                            worker.error = Some(format!("{BRANCH_CLEANUP_ERROR}: {err}"));
                        })
                        .await;
                        self.persist().await?;
                    }
                }
            }
        }
        self.retry_checkout_cleanups_locked(worker_id).await;
        self.sweep_merged_branches(worker_id).await;
        let record = self.worker(worker_id).await?;
        if record.status == WorkerStatus::Merged {
            // The one terminal end a worker is labelled at (design §4.7):
            // the merge landed and the record is Merged. The retryable
            // InReview cleanup path above logs nothing; its successful retry
            // arrives here. Label rows and nudge rows follow the record: a
            // routed worker labels its outcome and its unacted nudge.
            if logs_label(&record) {
                if let Some(row) = outcome_row(&record, "merged") {
                    self.append_dispatch_routing_row(&row);
                }
            }
            if logs_routing(&record) {
                if let Some(row) = nudge_ignored_row(&record) {
                    self.append_dispatch_routing_row(&row);
                }
            }
            // A project that keeps .coding/laya carries its decisions in git.
            // Best effort and off the merge path: a failed export never fails
            // a merge. It must follow the appends above, or the merge's own
            // outcome row misses the bundle.
            let (log, root) = (self.routing_log_path.clone(), self.workspace_root.clone());
            let _export = tokio::task::spawn_blocking(move || {
                if let Err(error) =
                    crate::mnemo2::laya_learnings::export_project_learnings(&log, &root)
                {
                    eprintln!("mnemo2: could not refresh the routing learnings: {error}");
                }
            });
        }
        Ok(record)
    }

    /// Retry the checkout removal for merged workers whose earlier removal
    /// failed: a folder something held at merge time, typically a shell whose
    /// working folder was inside it. Runs with the merge lock held. A removal
    /// that works (or finds the folder already gone) clears the note; one
    /// that still fails leaves the record as it was. Deleting the branch of a
    /// worker whose checkout is now gone is `sweep_merged_branches`'s job.
    async fn retry_checkout_cleanups_locked(&self, skip: &str) {
        let candidates: Vec<WorkerRecord> = {
            let records = self.records.lock().await;
            records
                .iter()
                .filter(|candidate| {
                    candidate.id != skip
                        && candidate.status == WorkerStatus::Merged
                        && candidate
                            .error
                            .as_deref()
                            .is_some_and(is_worktree_cleanup_error)
                })
                .cloned()
                .collect()
        };
        for candidate in candidates {
            let pool = matches!(
                worker_checkout(&self.workspace_root, &candidate),
                Some(CheckoutKind::Pool(_))
            );
            let other_worktrees = self.other_held_checkouts(&candidate.id).await;
            if cleanup_agent_worktree(
                &*self.git,
                &self.workspace_root,
                &candidate,
                &other_worktrees,
                self.state_dir(),
            )
            .await
            .is_err()
            {
                continue;
            }
            self.update_worker(&candidate.id, |worker| {
                if pool {
                    worker.worktree = PathBuf::new();
                }
                if worker
                    .error
                    .as_deref()
                    .is_some_and(is_worktree_cleanup_error)
                {
                    worker.error = None;
                }
            })
            .await;
            if let Err(error) = self.persist().await {
                eprintln!(
                    "mnemo2: could not persist checkout cleanup retry for worker '{}': {error}",
                    candidate.id
                );
            }
        }
    }

    /// App start: retry earlier stuck checkout removals, then the branch
    /// deletes they were blocking. Takes the merge lock itself.
    pub(super) async fn retry_leftover_cleanups(&self) {
        let _guard = self.merge_lock.lock().await;
        self.retry_checkout_cleanups_locked("").await;
        self.sweep_merged_branches("").await;
    }

    /// Retry the branch delete for earlier merged workers. Runs inside
    /// `merge_locked`, so the merge lock is held. Best effort and silent: a
    /// branch Git refuses to delete stays until the next merge.
    async fn sweep_merged_branches(&self, just_merged: &str) {
        let candidates: Vec<WorkerRecord> = {
            let records = self.records.lock().await;
            records
                .iter()
                .filter(|candidate| {
                    candidate.id != just_merged
                        && ledger::merged(candidate)
                        && owns_its_branch(candidate)
                        && !records.iter().any(|other| {
                            other.id != candidate.id && other.branch == candidate.branch
                        })
                })
                .cloned()
                .collect()
        };
        let mut cleared = false;
        for candidate in candidates {
            // A checkout folder that is still there means its cleanup failed;
            // leave the whole worker alone.
            if worker_checkout(&self.workspace_root, &candidate)
                .is_some_and(|checkout| std::fs::symlink_metadata(checkout.path()).is_ok())
            {
                continue;
            }
            if let Ok(true) = delete_merged_branch(&*self.git, &self.workspace_root, &candidate).await {
                self.update_worker(&candidate.id, |worker| {
                    if worker
                        .error
                        .as_deref()
                        .is_some_and(|error| error.starts_with(BRANCH_CLEANUP_ERROR))
                    {
                        worker.error = None;
                    }
                })
                .await;
                cleared = true;
            }
        }
        if cleared {
            let _ = self.persist().await;
        }
    }

    /// Revert a worker merge on the lead branch before it reaches main.
    pub async fn revert_merge(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        self.revert_merge_as(worker_id, false).await
    }

    pub(super) async fn revert_merge_as(
        &self,
        worker_id: &str,
        by_lead: bool,
    ) -> Result<WorkerRecord, String> {
        let worker = self.revert_locked(worker_id, by_lead).await?;
        self.after_revert(&worker).await;
        self.signal_board_changed();
        Ok(worker)
    }

    async fn revert_locked(&self, worker_id: &str, by_lead: bool) -> Result<WorkerRecord, String> {
        let _guard = self.merge_lock.lock().await;
        if !by_lead && self.lead_busy.load(Ordering::SeqCst) {
            return Err("the lead must be idle before revert".to_string());
        }
        phase3::require_clean_lead(&*self.git, &self.workspace_root, "lead").await?;
        let worker = self.worker(worker_id).await?;
        if worker.status != WorkerStatus::Merged {
            return Err("only a merged worker can be reverted".to_string());
        }
        let merge = worker
            .merge
            .clone()
            .ok_or_else(|| "worker has no merge record".to_string())?;
        if merge.revert_commit.is_some() {
            return Err("this worker merge was already reverted".to_string());
        }
        let target = current_branch(&*self.git, &self.workspace_root).await?;
        if target == "main" || target != merge.target {
            return Err("revert requires the original non-main lead branch".to_string());
        }
        let in_history =
            is_ancestor_or_no(&*self.git, &self.workspace_root, &merge.commit, "HEAD").await?;
        if !in_history {
            return Err("the original merge is not in the current lead history".to_string());
        }
        let landed =
            is_ancestor_or_no(&*self.git, &self.workspace_root, &merge.commit, "main").await?;
        if landed {
            return Err("the worker merge has already reached main".to_string());
        }
        let output = self
            .git
            .run(
                &self.workspace_root,
                &["revert", "--no-edit", "-m", "1", &merge.commit],
            )
            .await?;
        if !output.status.success() {
            let _ = self.git.run(&self.workspace_root, &["revert", "--abort"]).await;
            return Err(phase3::git_error(
                &["revert", "--no-edit", "-m", "1", &merge.commit],
                &output,
            ));
        }
        let revert = phase3::tip(&*self.git, &self.workspace_root).await?;
        self.update_worker(worker_id, |worker| {
            if let Some(merge) = worker.merge.as_mut() {
                merge.revert_commit = Some(revert.clone());
            }
            worker.error = None;
        })
        .await;
        self.persist().await?;
        let record = self.worker(worker_id).await?;
        // The revert is a quality signal about the merge, not a routing
        // decision, so it is logged in every routing mode: the quality report
        // pairs it with the worker's `outcome` row by `worker_id` (plan
        // dac2028d). Appended after the record is saved, so the row never
        // describes a revert that did not persist.
        self.append_dispatch_routing_row(&DispatchRoutingRow::Reverted {
            ts: unix_ms(),
            worker_id: record.id.clone(),
            plan_id: record.plan_id.clone().unwrap_or_default(),
            step: record.plan_step.map_or(0, |step| step + 1),
            revert_commit: revert,
        });
        Ok(record)
    }

    /// After a merge: tick the worker's plan step once its tasks are all
    /// closed with at least one merged, then try to close the plan. Board
    /// errors never fail the merge; they go to the lead in the notice. A tick
    /// that leaves only the plan's Integration check step undone starts the
    /// lead check that ticks it (plan 31fa0f84 step 2).
    pub(super) async fn after_merge(&self, worker: &WorkerRecord) {
        let (Some(plan_id), Some(step)) = (worker.plan_id.as_deref(), worker.plan_step) else {
            return;
        };
        let Some(board) = self.board() else {
            return;
        };
        let _guard = self.merge_lock.lock().await;
        let tasks: Vec<WorkerRecord> = self
            .records
            .lock()
            .await
            .iter()
            .filter(|w| w.plan_id.as_deref() == Some(plan_id) && w.plan_step == Some(step))
            .cloned()
            .collect();
        let number = step + 1;
        let mut lines = Vec::new();
        if !tasks.iter().any(ledger::merged) {
            return;
        }
        if tasks.iter().any(|w| !ledger::is_closed(w)) {
            return;
        }
        let outcome = merge_outcome_line(number, worker);
        let mut notice = None;
        let mut ticked = false;
        match board.tick(plan_id, step, &outcome) {
            Ok(true) => {
                ticked = true;
                lines.push(format!(
                    "Plan {plan_id} step {number} is done: {}.",
                    merge_done_line(number, worker)
                ));
                notice = Some(format!(
                    "tick:{}:{}",
                    worker.id,
                    worker.merge.as_ref().map_or("", |m| m.commit.as_str())
                ));
            }
            Ok(false) => {}
            Err(err) => {
                lines.push(format!(
                    "Plan {plan_id} step {number} could not be ticked: {err}"
                ));
                notice = Some(format!("tick-error:{}:{}", worker.id, now_key()));
            }
        }
        let ledger = RecordsLedger::new(self.records.clone())
            .with_repo(self.git.clone(), self.workspace_root.clone());
        // `tick` released the board lock; closing reads the records again.
        match board.try_close(plan_id, &ledger as &dyn TeamLedger).await {
            CloseOutcome::Closed {
                report_path,
                retired_notes,
                knowledge_nudge,
                spec_changes,
                spec_commit,
            } => {
                let relative = project_relative(&self.workspace_root, &report_path);
                lines.push(format!(
                    "Plan {plan_id} is closed. Review report: {relative}"
                ));
                for change in &spec_changes {
                    lines.push(format!("Spec change: {change}"));
                }
                if let Some(sha) = spec_commit {
                    lines.push(format!("Spec commit {sha}"));
                }
                for warning in &worker.spec_warnings {
                    lines.push(warning.clone());
                }
                if retired_notes > 0 {
                    lines.push(format!(
                        "{retired_notes} plan-scoped memory note(s) were retired into that report. Read them and re-store any durable fact without plan or branch references."
                    ));
                }
                // One memory line per close: the nudge when the plan
                // established nothing durable, the standing reminder otherwise.
                if knowledge_nudge {
                    lines.push(NO_DURABLE_RECORD_NUDGE.to_string());
                } else if self.external_lead_attached() {
                    lines.push(EXTERNAL_LEAD_MEMORY_REMINDER.to_string());
                }
                notice = Some(format!("closed:{plan_id}:{relative}"));
            }
            CloseOutcome::Blocked { reasons } => {
                lines.push(format!(
                    "Plan {plan_id} cannot close yet: {}",
                    reasons.join("; ")
                ));
                notice = Some(format!("blocked:{plan_id}:{}", reasons.join("|")));
            }
            CloseOutcome::NotReady { .. } => {}
        }
        // The merge that leaves the Integration check step as the plan's only
        // undone step is when the lead check that ticks it is due (plan
        // 31fa0f84 step 2): Mnemo starts it instead of asking the lead. The
        // line goes ahead of the Review line, inside the ~500 characters a
        // Monitor event line shows.
        if ticked {
            if let Some(line) = self.start_integration_check(plan_id).await {
                lines.push(line);
            }
        }
        let Some(key) = notice else {
            return;
        };
        // The review summary comes last: it is the one line the notice bounds,
        // so the step and close lines ahead of it stay inside the ~500
        // characters a Monitor event line shows.
        if let Some(summary) = recorded_review_summary(worker) {
            lines.push(notice_review_line(summary));
        }
        lines.push("Use plan_show for the plan's current state.".to_string());
        self.notify_lead(format!("board:{key}"), lines.join("\n"));
    }

    /// After a revert: reopen the step when no other merged task remains.
    async fn after_revert(&self, worker: &WorkerRecord) {
        let (Some(plan_id), Some(step)) = (worker.plan_id.as_deref(), worker.plan_step) else {
            return;
        };
        let Some(board) = self.board() else {
            return;
        };
        let _guard = self.merge_lock.lock().await;
        let still_merged = self.records.lock().await.iter().any(|w| {
            w.plan_id.as_deref() == Some(plan_id) && w.plan_step == Some(step) && ledger::merged(w)
        });
        if still_merged {
            return;
        }
        let number = step + 1;
        let note = format!(
            "{} ({}) was reverted, so no merged task remains for it",
            worker.name, worker.id
        );
        let text = match board.untick(plan_id, step, &note) {
            Ok(true) => format!("Plan {plan_id} step {number} is reopened: {note}"),
            Ok(false) => return,
            Err(err) => format!("Plan {plan_id} step {number} could not be reopened: {err}"),
        };
        self.notify_lead(
            format!("board:untick:{}:{}", worker.id, now_key()),
            format!("{text}\nUse plan_show for the plan's current state."),
        );
    }
}

/// What the merge-time spec-hygiene pass found (plan 95b64c9b, D4/D7/D8).
#[derive(Debug, Default)]
struct SpecHygiene {
    /// Plain-words warnings for the merge answer and the lead's notice.
    warnings: Vec<String>,
    /// Hand edits of spec files the worker's plan step declares.
    declared: Vec<DeclaredSpecEdit>,
    /// The reason recorded for a no-spec-impact plan that changed behaviour.
    decision: Option<String>,
}

/// The shortest confirmation a no-spec-impact plan may give once its diff
/// shows a behaviour signal.
const SPEC_IMPACT_REASON_MIN: usize = 20;

/// The gate between a passing review and the merge itself (plan 95b64c9b).
///
/// Three checks, all read-only: a changed spec file must be declared by the
/// worker's plan step (D8), a plan that declared no spec impact must confirm
/// the behaviour its diff shows (D7), and files owned by no capability are
/// warned about (D4). A read that fails never blocks the merge; it becomes a
/// warning saying the check could not run.
async fn spec_hygiene(
    git: &dyn Git,
    workspace_root: &Path,
    board: Option<Arc<PlanBoard>>,
    worker: &WorkerRecord,
    tip: &str,
    spec_impact_reason: Option<&str>,
) -> Result<SpecHygiene, String> {
    let mut hygiene = SpecHygiene::default();
    let openspec_dir = workspace_root.join(".coding").join("openspec");
    let config = match OpenSpecConfig::load(&openspec_dir) {
        Ok(config) => Some(config),
        Err(err) => {
            hygiene
                .warnings
                .push(format!("spec hygiene check could not run: {err}"));
            None
        }
    };
    let base = match git.head(workspace_root).await {
        Ok(head) => match git.merge_base(workspace_root, &head, tip).await {
            Ok(Some(base)) => base,
            Ok(None) => head,
            Err(err) => {
                hygiene
                    .warnings
                    .push(format!("spec hygiene check could not run: {err}"));
                return Ok(hygiene);
            }
        },
        Err(err) => {
            hygiene
                .warnings
                .push(format!("spec hygiene check could not run: {err}"));
            return Ok(hygiene);
        }
    };
    let paths = match git.diff_names(workspace_root, &base, tip).await {
        Ok(paths) => paths,
        Err(err) => {
            hygiene
                .warnings
                .push(format!("spec hygiene check could not run: {err}"));
            return Ok(hygiene);
        }
    };
    if let Some(config) = &config {
        let unowned = ownership::unowned_among(config, &paths);
        if !unowned.is_empty() {
            hygiene.warnings.push(format!(
                "Ownership warning: {} owned by no capability",
                unowned.join(", ")
            ));
        }
    }
    let Some(plan_id) = worker.plan_id.as_deref() else {
        return Ok(hygiene);
    };
    let Some(board) = board else {
        hygiene
            .warnings
            .push("spec hygiene check could not run: no plan board is attached".to_string());
        return Ok(hygiene);
    };
    let Some(step) = worker.plan_step else {
        return Ok(hygiene);
    };
    let plan = match board.get(plan_id) {
        Ok(plan) => plan,
        Err(err) => {
            hygiene
                .warnings
                .push(format!("spec hygiene check could not run: {err}"));
            return Ok(hygiene);
        }
    };
    let Some(step_text) = plan.steps.get(step).map(|step| step.text.as_str()) else {
        hygiene.warnings.push(format!(
            "spec hygiene check could not run: plan {plan_id} has no step {}",
            step + 1
        ));
        return Ok(hygiene);
    };
    for capability in spec_files_changed(&paths) {
        match declared_note(step_text, &capability) {
            Some(note) => hygiene.declared.push(DeclaredSpecEdit {
                step: step + 1,
                capability,
                note,
            }),
            None => {
                return Err(format!(
                    "{} changes .coding/openspec/specs/{capability}/spec.md but its plan step \
                     does not declare it. Spec prose changes go through the plan: plan_update \
                     spec_edits (applied and recorded at close), or add a line \
                     'Spec edit: {capability} — <note>' to the step.",
                    worker.id
                ))
            }
        }
    }
    let no_spec_impact = match board.no_spec_impact(plan_id) {
        Ok(reason) => reason,
        Err(err) => {
            hygiene
                .warnings
                .push(format!("spec hygiene check could not run: {err}"));
            return Ok(hygiene);
        }
    };
    let Some(config) = &config else {
        return Ok(hygiene);
    };
    if no_spec_impact.is_none() {
        return Ok(hygiene);
    }
    let diff = match git.run(workspace_root, &["diff", &base, tip]).await {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).into_owned()
        }
        Ok(output) => {
            hygiene.warnings.push(format!(
                "spec hygiene check could not run: git diff exited with {}",
                output.status
            ));
            return Ok(hygiene);
        }
        Err(err) => {
            hygiene
                .warnings
                .push(format!("spec hygiene check could not run: {err}"));
            return Ok(hygiene);
        }
    };
    let detected = match signals::detect(&diff, &config.behaviour_signals) {
        Ok(detected) => detected,
        Err(err) => {
            hygiene
                .warnings
                .push(format!("spec hygiene check could not run: {err}"));
            return Ok(hygiene);
        }
    };
    if detected.is_empty() {
        return Ok(hygiene);
    }
    let reason = spec_impact_reason.unwrap_or("").trim();
    if reason.chars().count() < SPEC_IMPACT_REASON_MIN {
        return Err(format!(
            "{} changes behaviour while its plan {plan_id} declared no spec impact:\n{}\n\
             This plan declared no spec impact. Confirm with team_merge spec_impact_reason \
             (why these are not specified behaviour), or add a spec delta with plan_update.",
            worker.id,
            signals::render(&detected)
        ));
    }
    let rendered = signals::render(&detected);
    let first: Vec<&str> = rendered
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(3)
        .collect();
    hygiene.decision = Some(format!(
        "spec impact none confirmed for {}: {reason} (signals: {}: {})",
        worker.id,
        detected.len(),
        first.join("; ")
    ));
    Ok(hygiene)
}

/// The capabilities whose spec files a diff changed: the first folder below
/// `.coding/openspec/specs/` of every changed `.md` (decision D8).
fn spec_files_changed(paths: &[String]) -> Vec<String> {
    let mut capabilities: Vec<String> = Vec::new();
    for path in paths {
        let path = path.trim_start_matches("./");
        let Some(rest) = path.strip_prefix(".coding/openspec/specs/") else {
            continue;
        };
        let Some((capability, file)) = rest.split_once('/') else {
            continue;
        };
        if capability.is_empty() || !file.ends_with(".md") {
            continue;
        }
        if !capabilities.iter().any(|known| known == capability) {
            capabilities.push(capability.to_string());
        }
    }
    capabilities
}

/// The note of the `Spec edit: <capability> — <note>` line of `step` that
/// declares `capability` (case-insensitive capability, one line per edit).
fn declared_note(step: &str, capability: &str) -> Option<String> {
    for line in step.lines() {
        let line = line.trim().trim_start_matches(['-', '*']).trim();
        let Some(rest) = strip_prefix_ignore_case(line, "spec edit:") else {
            continue;
        };
        let rest = rest.trim();
        let (named, note) = match rest.split_once('—') {
            Some((named, note)) => (named.trim(), note.trim()),
            None => match rest.split_once(" - ") {
                Some((named, note)) => (named.trim(), note.trim()),
                None => continue,
            },
        };
        if !named.eq_ignore_ascii_case(capability) || note.is_empty() {
            continue;
        }
        return Some(note.to_string());
    }
    None
}

/// `text` after `prefix`, compared without ASCII case.
fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&text[prefix.len()..])
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Queued lead calls (plan 55ffe93e step 4): a team_merge or team_route_fix
// that would be refused only because the worker's regression proof or Mnemo's
// check run for its tip is still running waits for that run instead, then
// runs through the very same entry point and reports as a notice.
// ---------------------------------------------------------------------------

/// How often a queued call looks again even without a release signal: a
/// safety net for a shutdown or a claim dropped without one.
const QUEUE_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// What a queued lead call waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QueueWait {
    /// The worker's regression proof (and any mutation run under its claim).
    Proof,
    /// Mnemo's check run for the worker's current tip.
    CheckRun,
}

impl QueueWait {
    /// What the answer and the notice call it.
    pub(super) fn label(self) -> &'static str {
        match self {
            QueueWait::Proof => "the regression proof",
            QueueWait::CheckRun => "the check run",
        }
    }
}

/// One queued lead call, with the arguments it runs with again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum QueuedCall {
    /// `team_merge`, as the lead called it.
    Merge {
        spec_impact_reason: Option<String>,
        by_lead: bool,
    },
    /// `team_route_fix`, as the lead called it.
    RouteFix {
        finding_id: String,
        tier: Option<String>,
    },
}

impl QueuedCall {
    /// The tool name the lead called.
    pub(super) fn tool(&self) -> &'static str {
        match self {
            QueuedCall::Merge { .. } => "team_merge",
            QueuedCall::RouteFix { .. } => "team_route_fix",
        }
    }
}

#[derive(Clone, Debug)]
struct QueuedEntry {
    seq: u64,
    call: QueuedCall,
    tip: String,
    wait: QueueWait,
}

/// The lead calls queued behind a running proof or check run, one per
/// worker. In memory only: a restart forgets them without a notice, and the
/// worker simply stays in review.
#[derive(Clone, Debug, Default)]
pub(super) struct QueuedCalls {
    entries: Arc<std::sync::Mutex<std::collections::HashMap<String, QueuedEntry>>>,
    next: Arc<std::sync::atomic::AtomicU64>,
}

impl QueuedCalls {
    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, QueuedEntry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queue `call` for `worker_id`, replacing what was queued for it; the
    /// new entry's number.
    fn put(&self, worker_id: &str, call: QueuedCall, tip: String, wait: QueueWait) -> u64 {
        let seq = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.lock().insert(
            worker_id.to_string(),
            QueuedEntry {
                seq,
                call,
                tip,
                wait,
            },
        );
        seq
    }

    /// Drop what is queued for `worker_id`: a new call replaces it.
    pub(super) fn remove(&self, worker_id: &str) -> Option<QueuedCall> {
        self.lock().remove(worker_id).map(|entry| entry.call)
    }

    /// The entry numbered `seq`, while it is still the one queued.
    fn current(&self, worker_id: &str, seq: u64) -> Option<QueuedEntry> {
        self.lock()
            .get(worker_id)
            .filter(|entry| entry.seq == seq)
            .cloned()
    }

    /// Take the entry numbered `seq` out of the queue, when it is still there.
    fn take(&self, worker_id: &str, seq: u64) -> Option<QueuedEntry> {
        let mut entries = self.lock();
        if entries.get(worker_id).is_some_and(|entry| entry.seq == seq) {
            return entries.remove(worker_id);
        }
        None
    }
}

/// The answer a queued call gives at once.
pub(super) fn queued_answer(tool: &str, worker_id: &str, wait: QueueWait) -> String {
    format!(
        "queued: {tool} for {worker_id} runs when {} finishes; its result arrives as a notice.",
        wait.label()
    )
}

/// Wait until neither a proof nor a check run holds `worker_id` (or the team
/// shuts down). A release signal wakes it; a short poll backs that up.
async fn wait_until_free(
    proving: &super::proving::Proving,
    check_runs: &super::check_run::CheckRuns,
    closed: &std::sync::atomic::AtomicBool,
    worker_id: &str,
) {
    loop {
        let proof_released = proving.released();
        let check_released = check_runs.released();
        let proof_wait = proof_released.notified();
        let check_wait = check_released.notified();
        tokio::pin!(proof_wait, check_wait);
        // Registered before the state is read, so a release in between
        // still wakes this.
        proof_wait.as_mut().enable();
        check_wait.as_mut().enable();
        if closed.load(Ordering::SeqCst)
            || (!proving.is_active(worker_id) && !check_runs.is_active(worker_id))
        {
            return;
        }
        tokio::select! {
            () = proof_wait => {}
            () = check_wait => {}
            () = tokio::time::sleep(QUEUE_POLL) => {}
        }
    }
}

/// What settling a queued call found.
enum Settled {
    /// It ran, was refused or was dropped; nothing is left to do.
    Done,
    /// Another run took the worker meanwhile: wait again.
    Waiting,
}

impl TeamRuntime {
    /// The worker's tip as its branch names it: a proof moves the checkout
    /// while it runs, the branch never.
    pub(super) async fn queue_tip(&self, worker: &WorkerRecord) -> Result<String, String> {
        let reference = format!("refs/heads/{}", worker.branch);
        self.git
            .resolve(&self.workspace_root, &reference)
            .await?
            .ok_or_else(|| format!("the worker branch {} cannot be read", worker.branch))
    }

    /// What a call on `worker` would wait for: `Ok(None)` when neither a
    /// proof nor a check run holds it, else the run, the tip it waits on and
    /// the checks that run records there. A check run for another tip (or
    /// one whose tip is unknown) is no reason to wait: its results would not
    /// be this tip's, so the run's own refusal stands.
    pub(super) async fn queue_wait(
        &self,
        worker: &WorkerRecord,
    ) -> Result<Option<(QueueWait, String, Vec<String>)>, String> {
        let proving = self.proving.is_active(&worker.id);
        let checking = self.check_runs.is_active(&worker.id);
        if !proving && !checking {
            return Ok(None);
        }
        let tip = self.queue_tip(worker).await?;
        if proving {
            return Ok(Some((QueueWait::Proof, tip, Vec::new())));
        }
        match self.check_runs.run_at(&worker.id) {
            Some((run_tip, commands)) if run_tip == tip => {
                Ok(Some((QueueWait::CheckRun, tip, commands)))
            }
            _ => Err(self.check_runs.busy_error(&worker.id)),
        }
    }

    /// Whether `team_merge` on `worker_id` waits only for its running proof or
    /// check run: `Ok(None)` when neither runs (the merge runs now), the run
    /// and the tip when every other gate the merge applies passes, and the
    /// refusal otherwise. Read-only: it never touches the checkout, which the
    /// run owns.
    pub(super) async fn merge_wait(
        &self,
        worker_id: &str,
        by_lead: bool,
        spec_impact_reason: Option<&str>,
    ) -> Result<Option<(QueueWait, String)>, String> {
        let _guard = self.merge_lock.lock().await;
        let worker = self.worker(worker_id).await?;
        let Some((wait, tip, pending)) = self.queue_wait(&worker).await? else {
            return Ok(None);
        };
        if let Some(error) = self.unfinished_agent_refusal(&worker) {
            return Err(error);
        }
        if worker.kind == "audit" {
            return Err(AUDIT_NEVER_MERGED.to_string());
        }
        if !by_lead && self.lead_busy.load(Ordering::SeqCst) {
            return Err("the lead must be idle before merge".to_string());
        }
        if self.worker_is_busy(worker_id).await {
            return Err("the worker must be idle before merge".to_string());
        }
        let target = current_branch(&*self.git, &self.workspace_root)
            .await
            .map_err(|err| format!("could not resolve the lead branch: {err}"))?;
        if target == "main" {
            return Err("Mnemo2 never merges a worker directly into main".to_string());
        }
        phase3::require_clean_lead(&*self.git, &self.workspace_root, "lead").await?;
        let lane = self.review_lane(&tip, &worker.review_risk).await?;
        // A running proof decides the regression gate when it ends: the
        // queued merge reads its outcome then.
        let proof = super::proving::MergeProof::default();
        let records = self.records.lock().await.clone();
        validate_merge_pending(&worker, &tip, &records, &lane, &proof, &pending)?;
        if wait != QueueWait::CheckRun {
            let required = self.check_list_at(&worker.worktree, &tip).await;
            if let Some(command) =
                super::check_run::first_unpassed(&required, &worker.checks, &tip)
            {
                return Err(format!(
                    "check '{command}' has not passed on the merge-time tip; run team_run_checks"
                ));
            }
        }
        spec_hygiene(
            &*self.git,
            &self.workspace_root,
            self.board(),
            &worker,
            &tip,
            spec_impact_reason,
        )
        .await?;
        Ok(Some((wait, tip)))
    }

    /// Queue `call` for `worker_id` behind `wait` and start following it; the
    /// answer to give at once. `None` when this runtime has no handle on
    /// itself yet (no board was attached): the caller then refuses as before.
    pub(super) fn queue_call(
        &self,
        worker_id: &str,
        call: QueuedCall,
        tip: String,
        wait: QueueWait,
    ) -> Option<String> {
        let team = Arc::downgrade(&self.usage_limits.team()?);
        let tool = call.tool();
        let seq = self.queued_calls.put(worker_id, call, tip, wait);
        let proving = self.proving.clone();
        let check_runs = self.check_runs.clone();
        let closed = self.persistence.closed.clone();
        let id = worker_id.to_string();
        tokio::spawn(async move {
            loop {
                wait_until_free(&proving, &check_runs, &closed, &id).await;
                if closed.load(Ordering::SeqCst) {
                    return;
                }
                let Some(team) = team.upgrade() else {
                    return;
                };
                match Box::pin(team.settle_queued(&id, seq)).await {
                    Settled::Done => return,
                    Settled::Waiting => {}
                }
            }
        });
        Some(queued_answer(tool, worker_id, wait))
    }

    /// Run the queued call numbered `seq` now that its run ended, through the
    /// same entry point the lead's call takes, and tell the lead the result.
    async fn settle_queued(&self, worker_id: &str, seq: u64) -> Settled {
        let Some(entry) = self.queued_calls.current(worker_id, seq) else {
            return Settled::Done;
        };
        let tool = entry.call.tool();
        let header = format!("worker_id={worker_id}");
        let worker = match self.worker(worker_id).await {
            Ok(worker) => worker,
            Err(error) => {
                self.queued_calls.take(worker_id, seq);
                self.queue_notice(
                    worker_id,
                    format!("{header}\nMnemo dropped the queued {tool} for {worker_id}: {error}"),
                );
                return Settled::Done;
            }
        };
        let tip = self.queue_tip(&worker).await.unwrap_or_default();
        if tip != entry.tip {
            self.queued_calls.take(worker_id, seq);
            self.queue_notice(
                worker_id,
                format!(
                    "{header}\nMnemo dropped the queued {tool} for {worker_id}: its tip moved from {} to {} while {} ran. Nothing ran; review the new tip and call {tool} again.",
                    super::short_sha(&entry.tip),
                    super::short_sha(&tip),
                    entry.wait.label()
                ),
            );
            return Settled::Done;
        }
        let still = match &entry.call {
            QueuedCall::Merge {
                spec_impact_reason,
                by_lead,
            } => self
                .merge_wait(worker_id, *by_lead, spec_impact_reason.as_deref())
                .await
                .map(|wait| wait.is_some()),
            QueuedCall::RouteFix { finding_id, tier } => self
                .route_fix_wait(worker_id, finding_id, tier.as_deref())
                .await
                .map(|wait| wait.is_some()),
        };
        match still {
            // A new run took the worker meanwhile: keep waiting for it.
            Ok(true) => return Settled::Waiting,
            Ok(false) => {}
            Err(error) => {
                self.queued_calls.take(worker_id, seq);
                self.queue_notice(worker_id, queued_refusal(worker_id, tool, entry.wait, &error));
                return Settled::Done;
            }
        }
        if self.queued_calls.take(worker_id, seq).is_none() {
            return Settled::Done;
        }
        let result = match &entry.call {
            QueuedCall::Merge {
                spec_impact_reason,
                by_lead,
            } => {
                Box::pin(self.merge_with_reason(worker_id, *by_lead, spec_impact_reason.as_deref()))
                    .await
            }
            QueuedCall::RouteFix { finding_id, tier } => {
                Box::pin(self.route_fix_with_tier(worker_id, finding_id, tier.as_deref())).await
            }
        };
        let text = match result {
            Ok(worker) => format!(
                "{header}\nThe queued {tool} for {worker_id} ran after {} finished.\n{}",
                entry.wait.label(),
                self.queued_call_output(&entry.call, worker).await
            ),
            Err(error) => queued_refusal(worker_id, tool, entry.wait, &error),
        };
        self.queue_notice(worker_id, text);
        Settled::Done
    }

    fn queue_notice(&self, worker_id: &str, text: String) {
        let _ = self.signals.send(super::BoardSignal::Notice {
            key: format!("queued:{worker_id}:{}", super::now_key()),
            text,
        });
    }
}

/// The notice of a queued call its gate refused once its run ended.
fn queued_refusal(worker_id: &str, tool: &str, wait: QueueWait, error: &str) -> String {
    let next = match tool {
        "team_merge" => "Nothing was merged. Fix what it names (team_route_fix for a failed check or an open proof finding), then call team_merge again.",
        _ => "Nothing was routed. Fix what it names, then call team_route_fix again.",
    };
    format!(
        "worker_id={worker_id}\nThe queued {tool} for {worker_id} was refused after {} finished: {error}\n{next}",
        wait.label()
    )
}

#[cfg(test)]
mod tests {
    use crate::mnemo2::team::check_run::remote_testkit;

    /// A remote worker whose node checkout has uncommitted changes is refused
    /// before the merge reads anything: the merge would carry less than the
    /// worker has, and the refusal names the host and the files.
    // Real-git tier: the remote rig runs a real hub and node, whose repository work is real git.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn merge_refuses_dirty_remote_worker() {
        let rig = remote_testkit::Rig::start().await;
        let (record, remote, _tip) = rig.worker_on_node("abcd1234", true).await;
        let team = rig.team().await;
        team.records.lock().await.push(record.clone());

        // The worker keeps editing its node checkout and does not commit.
        std::fs::write(
            std::path::PathBuf::from(&remote.path).join("half-done.txt"),
            "not committed\n",
        )
        .expect("dirty the node checkout");

        let error = team
            .merge_as("abcd1234", true)
            .await
            .expect_err("a dirty node checkout refuses the merge");
        assert!(
            error.contains("worker 'abcd1234' has uncommitted changes on host 'node-a'"),
            "{error}"
        );
        assert!(error.contains("half-done.txt"), "{error}");
        assert!(error.contains("ask it to commit them"), "{error}");
    }
}

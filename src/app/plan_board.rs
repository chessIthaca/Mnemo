// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The Mnemo2 plan board (`.coding/design/mnemo2.md` Phase 6).
//!
//! The lead holds any number of plans at once; each is a plan file under
//! `.coding/plans/` in the kernel's plan-file format (steps, `## Progress`,
//! `## Decisions`), and `board.json` beside them records which plans are
//! open, closed, or abandoned. Plans are the record of intent: they outlive
//! their close and are digested into project memory.
//!
//! Step numbers in this API are 1-based where a model or a worker sees them
//! (`brief_for`, [`BoardStep::number`]) and 0-based where the host's task
//! records and the [`TeamLedger`] use them (`tick`, `untick`); each method
//! says which.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::app::backlog::{BacklogStatus, BacklogStore};
use crate::app::openspec::archive::{self, DeclaredSpecEdit, SpecEdit};
use crate::app::openspec::drift::{
    run_drift_with_timeout, DriftInput, DriftItem, DriftKind, SpecDriftChecker, DRIFT_CALL_TIMEOUT,
    DRIFT_PREVIEW_TIMEOUT,
};
use crate::app::openspec::hygiene::HygieneReport;
use crate::app::openspec::ownership;
use crate::app::openspec::schema::{OpenSpecConfig, ResolvedSchema, Schema};
use crate::app::openspec::SpecCommitter;
use crate::app::team_ledger::{CloseEvidence, PlanReview, TeamLedger};
use crate::app::tool::workflow::plan::{
    bug_fixing_gate, collapse_whitespace, context_issue, escape_section_markers,
    resumability_gate_error, step_issue,
};
use crate::app::workflow::plan_file::render_spec_changes;
use crate::app::workflow::{PlanFile, PlanKind};
use crate::openspec::{apply, consolidate_revisions, summary_lines, Capability, Delta, Spec};
use crate::codegraph::CodeGraph;
use crate::memory::knowledge::KnowledgeStore;
use crate::memory::{plan_scope, Memory, MemoryFilter, MemoryRecordType, MemoryStoreTrait};

/// The plan-refresh sentence included in every worker brief. Agent prompts
/// replace this exact text with the tool available to a Claude Code agent.
pub const PLAN_READ_TOOL_GUIDANCE: &str = "Re-read this plan at any time with the plan_read tool: the lead may record decisions or interfaces after you start.";

/// The board file name inside the plans dir.
const BOARD_FILE: &str = "board.json";

/// Minimum length of a recorded closing verification, after collapsing
/// whitespace.
pub const CLOSING_VERIFICATION_MIN_CHARS: usize = 40;

/// The header of the step appended when steps run in parallel.
const INTEGRATION_HEADER: &str = "Integration check";
const INTEGRATION_STEP: &str = "**Integration check** — run the combined result (build, tests, or launching the entry point) and verify the parallel steps fit together; fix any seam breakage.";

/// Where a board plan stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BoardStatus {
    /// Being worked; the lead's tail lists it.
    Open,
    /// Every step done and the close gates passed; a review report exists.
    Closed,
    /// Closed without review, with a recorded reason.
    Abandoned,
}

impl BoardStatus {
    /// The lowercase token the UI and the tools show.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Abandoned => "abandoned",
        }
    }
}

/// One step of a board plan, as the lead and the UI see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BoardStep {
    /// 1-based step number.
    pub number: usize,
    /// The bold punchline, when the step text starts with one.
    pub header: Option<String>,
    /// The full step text.
    pub text: String,
    /// Whether the step is checked off.
    pub done: bool,
}

/// A board plan: the plan file's steps joined with the board's status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BoardPlan {
    /// The 8-hex plan id (the plan file's stem).
    pub id: String,
    pub title: String,
    pub goal: String,
    /// `implementation`, `research`, or `bug_fixing`.
    pub kind: String,
    pub status: BoardStatus,
    /// Epoch milliseconds the plan closed or was abandoned.
    pub closed_at_ms: Option<u64>,
    /// The closing review report (absolute path), once closed.
    pub report_path: Option<String>,
    /// Structured OpenSpec changes, also rendered into the plan markdown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spec_deltas: Vec<Delta>,
    /// OpenSpec prose edits this plan carries, applied at close.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spec_edits: Vec<SpecEdit>,
    /// Close-time drift findings on this plan's merged specs; an open one
    /// blocks the close until the lead fixes or waives it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spec_findings: Vec<SpecFinding>,
    /// The plan's context paragraph (why, constraints, intent).
    pub context: String,
    /// OpenSpec schema reference captured when the plan was created.
    pub schema: String,
    /// Additional schema artifacts keyed by artifact id.
    pub sections: BTreeMap<String, String>,
    /// The explicit no-spec-impact declaration's reason, when the plan
    /// carries one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_spec_impact: Option<String>,
    /// The passing lead check recorded for this plan, with the merges it held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lead_check: Option<LeadCheckPass>,
    /// The external lead's closing verification, with the merges it was made on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closing_verification: Option<ClosingVerification>,
    pub steps: Vec<BoardStep>,
}

/// What `plan_create` takes.
#[derive(Debug, Clone, Default)]
pub struct PlanDraft {
    pub title: String,
    pub goal: String,
    /// Why the work exists, constraints, prior decisions.
    pub context: String,
    pub kind: PlanKind,
    /// The symptom of a `bug_fixing` plan (required for that kind).
    pub bug: Option<String>,
    pub steps: Vec<String>,
    /// Interface contracts (exports, signatures, data shapes, file
    /// ownership) recorded as dated entries in `## Interfaces`.
    pub interfaces: Vec<String>,
    /// Observable acceptance scenarios, one per entry, recorded as bullets
    /// in `## Acceptance scenarios` (high-risk dispatch requires one).
    pub acceptance: Vec<String>,
    /// OpenSpec changes to validate, store, and render with this plan.
    pub spec_deltas: Vec<Delta>,
    /// OpenSpec prose sections this plan replaces at close.
    pub spec_edits: Vec<SpecEdit>,
    /// The explicit no-spec-impact declaration's reason: presence
    /// declares the plan changes no specified behavior, exempting it
    /// from the spec-impact gate.
    pub no_spec_impact: Option<String>,
}

/// What `plan_update` takes. Nothing already recorded is rewritten.
#[derive(Debug, Clone, Default)]
pub struct PlanEdit {
    /// Appended to the plan's context as a new paragraph.
    pub context_append: Option<String>,
    /// Appended as a dated entry to `## Decisions`.
    pub decision: Option<String>,
    /// Appended as a dated entry to `## Interfaces`: a contract between
    /// steps (exports, signatures, data shapes, file ownership).
    pub interface: Option<String>,
    /// Appended as a dated line to `## Progress`: execution state (commits,
    /// review status, what is next). Never part of a worker brief.
    pub progress_note: Option<String>,
    /// New steps appended after the existing ones.
    pub add_steps: Vec<String>,
    /// Acceptance scenarios appended to `## Acceptance scenarios`; one
    /// already recorded is not repeated.
    pub add_acceptance: Vec<String>,
    /// OpenSpec changes appended to the plan's existing deltas.
    pub spec_deltas: Vec<Delta>,
    /// OpenSpec prose sections appended to the plan's existing edits.
    pub spec_edits: Vec<SpecEdit>,
    /// The regression test of a `bug_fixing` plan.
    pub regression_test: Option<String>,
    /// Declare the fix feature-scale (the close then needs a "Landed design"
    /// context amendment).
    pub landed_design: bool,
    /// Declare that the steps this edit adds change no specified behavior: the
    /// reason exempts them from the spec-impact gate that otherwise demands a
    /// delta for every capability whose governed files they touch.
    pub no_spec_impact: Option<String>,
}

/// The close nudge shown when an attached external lead closed an
/// implementation or research plan without recording durable knowledge: a
/// prompt to record what the spec, the plan and the code cannot show, never a
/// refusal. A plan whose spec changes already describe the behaviour, and that
/// recorded no decision, settled nothing beyond the spec, so it is not nudged
/// at all.
pub const NO_DURABLE_RECORD_NUDGE: &str = "This plan closed without a new durable record. Record one only if the plan settled something the spec, the plan and the code cannot show: a DECISION: (why this choice over the alternatives), a HOW: (a workflow that will recur) or a BUG: root cause. Otherwise skip it; a SPEC: record is not needed when the plan's spec changes already describe the behaviour.";

/// The result of [`PlanBoard::try_close`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseOutcome {
    /// The plan closed; the review report is at `report_path`.
    /// `retired_notes` counts the plan-scoped memory notes the close
    /// retired into the report (`memory::plan_scope`). `knowledge_nudge` is
    /// set when the attached external lead closed an implementation or
    /// research plan with no new durable record, so the close result can
    /// prompt for one without blocking the close — except for a plan whose
    /// spec changes already describe the behaviour and that recorded no
    /// decision, which settled nothing the spec does not show.
    Closed {
        report_path: String,
        retired_notes: usize,
        knowledge_nudge: bool,
        /// Plain-words lines for every spec delta entry and prose edit this
        /// close applied: `<capability>: <summary line>`.
        spec_changes: Vec<String>,
        /// The short sha of the one commit holding the spec merge and its
        /// archive folder, when a committer was wired.
        spec_commit: Option<String>,
    },
    /// Steps are still undone.
    NotReady { reasons: Vec<String> },
    /// The team review or a kind gate refused; the plan stays open.
    Blocked { reasons: Vec<String> },
}

/// What [`PlanBoard::backfill_spec`] did: the outcome of recording a closed
/// plan's spec change after the fact (decision D9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackfillOutcome {
    /// Plain-words lines for every delta entry and prose edit the backfill
    /// applied: `<capability>: <summary line>`.
    pub spec_changes: Vec<String>,
    /// The short sha of the one `spec: backfill plan …` commit, when a
    /// committer was wired.
    pub spec_commit: Option<String>,
    /// The archive folder this backfill wrote, relative to the repository
    /// root, ending in `-backfill`.
    pub archive_dir: String,
}

fn default_schema_reference() -> String {
    "spec-driven@1".to_string()
}

/// Where a close-time spec drift finding stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    /// Still blocks the plan's close.
    Open,
    /// The lead removed the quoted text from the merged spec.
    Fixed,
    /// The lead accepted the finding with a written reason.
    Waived,
}

impl FindingStatus {
    /// The lowercase token the tools and the board show.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Fixed => "fixed",
            Self::Waived => "waived",
        }
    }
}

/// One close-time drift finding on a plan's merged spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecFinding {
    /// The finding's short id: `d1`, `d2`, … unique per plan.
    pub id: String,
    /// What kind of drift it is.
    pub kind: DriftKind,
    /// The capability whose `spec.md` carries it.
    pub capability: String,
    /// The quoted text, verbatim from the merged spec.
    pub excerpt: String,
    /// One sentence saying why the plan's changes contradict it.
    pub explanation: String,
    /// Where the finding stands.
    pub status: FindingStatus,
    /// The lead's reason: the waiver's, or the one recorded for a fix.
    #[serde(default)]
    pub reason: String,
}

impl SpecFinding {
    /// The plain-words name of the finding's kind.
    pub fn kind_words(&self) -> &'static str {
        drift_kind_words(self.kind)
    }
}

/// The plain-words name of a drift kind, for the close notice and the tools.
fn drift_kind_words(kind: DriftKind) -> &'static str {
    match kind {
        DriftKind::StaleStatement => "stale statement",
        DriftKind::ConflictingRequirements => "conflicting requirements",
        DriftKind::AnsweredQuestion => "answered question",
        DriftKind::ChangedRow => "changed table row",
    }
}

/// A passing lead check recorded on a plan's board row: the tip it passed at,
/// the plan's landed merges it held, and when it was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadCheckPass {
    pub tip: String,
    pub merges: Vec<String>,
    pub at_ms: u64,
}

/// The external lead's closing verification recorded on a plan's board row:
/// what it exercised on the integrated tree, the merges it was made on, and
/// when it was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosingVerification {
    pub text: String,
    pub merges: Vec<String>,
    pub at_ms: u64,
}

/// One `board.json` row.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct BoardEntry {
    id: String,
    status: BoardStatus,
    created_at_ms: u64,
    #[serde(default)]
    closed_at_ms: Option<u64>,
    #[serde(default)]
    report_path: Option<String>,
    #[serde(default)]
    abandon_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    spec_deltas: Vec<Delta>,
    /// OpenSpec prose sections this plan replaces at close.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    spec_edits: Vec<SpecEdit>,
    /// The close-time drift findings on this plan's merged specs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    spec_findings: Vec<SpecFinding>,
    /// The hash of the deltas and edits the last drift pass ran over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    drift_hash: Option<String>,
    /// The per-capability hash of the merged text and change lines the last
    /// completed drift check ran over, so a retry after a fix re-checks only
    /// the specs whose merged text changed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    drift_checked: BTreeMap<String, String>,
    /// The schema selected at creation; later config changes do not replace it.
    #[serde(default = "default_schema_reference")]
    schema: String,
    /// Additional schema artifacts keyed by artifact id.
    #[serde(default)]
    sections: BTreeMap<String, String>,
    /// The explicit no-spec-impact declaration's reason, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    no_spec_impact: Option<String>,
    /// Spec files a worker edited by hand, declared by the plan step that
    /// changed them (decision D8). Their close changes no body, only the
    /// capability's spec-level History line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    declared_spec_edits: Vec<DeclaredSpecEdit>,
    /// What this closed plan's spec was backfilled with after the fact
    /// (decision D9): one record per `plan_backfill_spec` call, so a plan that
    /// already recovered its spec trail is not reported as owing one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    backfills: Vec<BackfillRecord>,
    /// The passing lead check recorded for this plan, with the merges it held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lead_check: Option<LeadCheckPass>,
    /// The external lead's closing verification, with the merges it was made on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closing_verification: Option<ClosingVerification>,
}

/// One spec backfill of a closed plan (decision D9).
///
/// Kept on the board row rather than in the plan file: the plan is closed and
/// its record must not change, while the board stays the place a later hygiene
/// report reads the recovered spec trail from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackfillRecord {
    /// The date the backfill ran, `YYYY-MM-DD`.
    pub date: String,
    /// The requirement deltas it applied to the current specs.
    pub deltas: Vec<Delta>,
    /// The prose edits it applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<SpecEdit>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct BoardFile {
    plans: Vec<BoardEntry>,
}

/// What one close's spec step did, handed between the two locked phases.
#[derive(Debug, Default)]
struct SpecClose {
    /// Every file the close wrote, the archive marker included.
    written: Vec<PathBuf>,
    /// Plain-words change lines for the close notice.
    changes: Vec<String>,
    /// The archive marker existed already: only leftover commits remain.
    already_archived: bool,
    /// The plan title, for the commit message.
    title: String,
}

type EditObserver = dyn Fn(&str, &[&'static str]) + Send + Sync;

/// Where a background spec drift preview delivers its findings.
///
/// The Mnemo2 runtime wires one that sends a team lead notice. A board without
/// a sink keeps the synchronous preview in the plan tool's result.
#[async_trait::async_trait]
pub trait DriftNoticeSink: Send + Sync {
    /// Deliver `text` as one notice. `key` is unique per preview run: a notice
    /// loop that already delivered a key drops a repeat of it.
    async fn notice(&self, key: String, text: String);
}

/// The lead notice a background drift preview delivers: the same lines the
/// synchronous preview appends to a plan tool's result.
pub fn drift_preview_notice(id: &str, lines: &[String]) -> String {
    let mut text = format!(
        "Spec drift preview for plan {id} (advisory; the close gate blocks on these): {} item(s)",
        lines.len()
    );
    for line in lines {
        text.push_str(&format!("\n- {line}"));
    }
    text.push_str(
        "\nFix them with plan_update spec_edits or a modified requirement; the close checks again.",
    );
    text
}

/// The plans of one project. Every call takes the interior lock, so
/// concurrent tool calls and host commands serialize on the files.
pub struct PlanBoard {
    plans_dir: PathBuf,
    reviews_dir: PathBuf,
    memory: Option<Arc<dyn MemoryStoreTrait>>,
    knowledge: Option<Arc<KnowledgeStore>>,
    codegraph: Option<Arc<CodeGraph>>,
    /// The external-lead close gate is opt-in so the built-in lead keeps its
    /// prompt-driven memory workflow.
    external_lead_attached: AtomicBool,
    edit_observer: Mutex<Option<Arc<EditObserver>>>,
    /// Commits the spec files a close writes; `None` in tests and old callers,
    /// which then write the files and leave them for the lead to commit.
    committer: Option<Arc<dyn SpecCommitter>>,
    /// The optional cheap-model half of the close-time drift pass; `None`
    /// leaves the deterministic heuristic alone, which is the rule in tests.
    drift_checker: Option<Arc<dyn SpecDriftChecker>>,
    /// Where a background drift preview sends its findings; `None` keeps the
    /// preview synchronous, which is the rule in tests and the headless engine.
    drift_notice: Option<Arc<dyn DriftNoticeSink>>,
    /// The newest background preview of each plan, by plan id: an older run
    /// that finds a larger number here delivers nothing.
    preview_generation: Mutex<HashMap<String, u64>>,
    lock: Mutex<()>,
}

impl PlanBoard {
    /// A board over `plans_dir` (`.coding/plans/`) writing close reports to
    /// `reviews_dir` (`.coding/reviews/`).
    pub fn new(plans_dir: impl Into<PathBuf>, reviews_dir: impl Into<PathBuf>) -> Self {
        Self {
            plans_dir: plans_dir.into(),
            reviews_dir: reviews_dir.into(),
            memory: None,
            knowledge: None,
            codegraph: None,
            external_lead_attached: AtomicBool::new(false),
            edit_observer: Mutex::new(None),
            committer: None,
            drift_checker: None,
            drift_notice: None,
            preview_generation: Mutex::new(HashMap::new()),
            lock: Mutex::new(()),
        }
    }

    /// Wire the git seam a close commits its spec merge through.
    ///
    /// Without it a close writes the spec files as it always did; with it the
    /// one `spec: close plan …` commit is part of the close, and a failed
    /// commit blocks the close instead of leaving the merge uncommitted.
    pub fn with_committer(mut self, committer: Arc<dyn SpecCommitter>) -> Self {
        self.committer = Some(committer);
        self
    }

    /// Wire the cheap model the close-time drift pass asks after the
    /// deterministic stale-status check.
    ///
    /// Without it a close runs the heuristic alone; a model failure never
    /// blocks a close either way.
    pub fn with_drift_checker(mut self, checker: Arc<dyn SpecDriftChecker>) -> Self {
        self.drift_checker = Some(checker);
        self
    }

    /// Wire where a background spec drift preview delivers its findings.
    ///
    /// With a sink, `plan_create` and `plan_update` start the preview with
    /// [`PlanBoard::start_drift_preview`] and return without waiting for it;
    /// without one they run the synchronous [`PlanBoard::drift_preview`].
    pub fn with_drift_notice(mut self, sink: Arc<dyn DriftNoticeSink>) -> Self {
        self.drift_notice = Some(sink);
        self
    }

    /// Resolve one close-time spec drift finding.
    ///
    /// `fixed` is accepted only when the finding's quoted text is gone from
    /// the capability's merged spec; `waived` needs a reason of at least ten
    /// characters. Either way the resolution is recorded as a plan decision.
    pub async fn resolve_spec_finding(
        &self,
        plan_id: &str,
        finding_id: &str,
        status: FindingStatus,
        reason: &str,
    ) -> Result<String, String> {
        if status == FindingStatus::Open {
            return Err("a finding is resolved as 'fixed' or 'waived', not reopened".to_string());
        }
        let reason = collapse_whitespace(reason);
        if status == FindingStatus::Waived && reason.chars().count() < 10 {
            return Err(format!(
                "waiving spec drift {finding_id} needs a reason of at least 10 characters"
            ));
        }
        let finding = {
            let _guard = self.guard();
            let board = self.load_board()?;
            let entry = board
                .plans
                .iter()
                .find(|entry| entry.id == plan_id)
                .ok_or_else(|| unknown(plan_id))?;
            entry
                .spec_findings
                .iter()
                .find(|finding| finding.id == finding_id)
                .cloned()
                .ok_or_else(|| format!("plan {plan_id} has no spec finding '{finding_id}'"))?
        };
        if status == FindingStatus::Fixed {
            let merged = {
                let _guard = self.guard();
                let board = self.load_board()?;
                let entry = board
                    .plans
                    .iter()
                    .find(|entry| entry.id == plan_id)
                    .ok_or_else(|| unknown(plan_id))?;
                self.merged_spec_texts(entry)?
            };
            if let Some(text) = merged.get(&finding.capability) {
                if text.contains(&finding.excerpt) {
                    return Err(format!(
                        "the excerpt still appears in {}'s merged spec",
                        finding.capability
                    ));
                }
            }
        }
        // A fix needs no prose of its own, but the decisions line still says
        // what happened rather than ending in an empty tail.
        let recorded = if reason.is_empty() {
            "the excerpt is gone from the merged spec".to_string()
        } else {
            reason
        };
        let note = format!("spec drift {finding_id} {}: {recorded}", status.as_str());
        let _guard = self.guard();
        let mut board = self.load_board()?;
        let mut plan = self.load_plan(plan_id)?;
        let entry = board
            .plans
            .iter_mut()
            .find(|entry| entry.id == plan_id)
            .ok_or_else(|| unknown(plan_id))?;
        let Some(slot) = entry
            .spec_findings
            .iter_mut()
            .find(|finding| finding.id == finding_id)
        else {
            return Err(format!("plan {plan_id} has no spec finding '{finding_id}'"));
        };
        slot.status = status;
        slot.reason = recorded.clone();
        push_line(&mut plan.decisions, format!("- {}: {note}", today()));
        self.save_plan(plan_id, &plan, entry)?;
        self.save_board(&board)?;
        Ok(format!(
            "Spec drift {finding_id} on plan {plan_id} is {}: {recorded}.",
            status.as_str()
        ))
    }

    /// Run the close-time drift pass over the plan's merged specs.
    ///
    /// Runs only while the plan is open, has spec changes, and is not already
    /// archived, and only when a spec's merged text changed since its last
    /// completed check (the deltas and edits hash on the entry is the coarse
    /// gate). The specs are checked concurrently, in the order the merged text
    /// lists them, so the finding ids stay in capability order. A spec whose
    /// merged text and change lines match its last completed check is skipped
    /// entirely — no heuristic pass, no model call — and its findings stay as
    /// they are. Every model call is bounded by [`DRIFT_CALL_TIMEOUT`]; a spec
    /// whose check failed or timed out is checked again on the next attempt.
    /// Findings already on the entry — resolved or open, matched by capability
    /// and excerpt — are never re-added. No lock is held across the model
    /// awaits: the merged texts are prepared under the guard, checked outside
    /// it, and merged back in.
    async fn drift_gate(&self, id: &str) -> Result<Vec<String>, String> {
        // The plan-wide hash, the specs to check, and every current spec's own
        // hash (what the merged-back entry remembers once the checks are done).
        let (hash, wanted, current) = match self.prepare_drift(id, true)? {
            DriftPreparation::Nothing => return Ok(Vec::new()),
            DriftPreparation::Recorded(reasons) => return Ok(reasons),
            DriftPreparation::Work {
                hash,
                wanted,
                current,
            } => (hash, wanted, current),
        };
        let mut checked: BTreeMap<String, String> = current.into_iter().collect();
        let mut complete = true;
        let mut items = Vec::new();
        // Results arrive in input order: finding ids keep the capability order.
        // Every current spec's hash is already in `checked`; a spec whose check
        // did not complete is dropped from it so the next attempt checks it.
        for outcome in self.check_drift(wanted, DRIFT_CALL_TIMEOUT).await {
            if !outcome.completed {
                checked.remove(&outcome.input.capability);
                complete = false;
            }
            items.extend(outcome.items);
        }
        let _guard = self.guard();
        let mut board = self.load_board()?;
        let Some(entry) = board.plans.iter_mut().find(|entry| entry.id == id) else {
            return Err(unknown(id));
        };
        if entry.status != BoardStatus::Open {
            return Ok(Vec::new());
        }
        let mut next = entry
            .spec_findings
            .iter()
            .filter_map(|finding| finding.id.strip_prefix('d')?.parse::<usize>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        for item in items {
            if entry
                .spec_findings
                .iter()
                .any(|known| known.capability == item.capability && known.excerpt == item.excerpt)
            {
                continue;
            }
            entry.spec_findings.push(SpecFinding {
                id: format!("d{next}"),
                kind: item.kind,
                capability: item.capability,
                excerpt: item.excerpt,
                explanation: item.explanation,
                status: FindingStatus::Open,
                reason: String::new(),
            });
            next += 1;
        }
        entry.drift_checked = checked;
        // The plan-wide hash is only remembered when every spec check
        // completed: a failed or timed out check must run again next time.
        entry.drift_hash = complete.then_some(hash);
        let reasons = open_finding_reasons(entry, id);
        self.save_board(&board)?;
        Ok(reasons)
    }

    /// The prepare phase of the drift pass: the specs the plan's spec changes
    /// touch, the merged text the close would write for each, and which of them
    /// still need a check.
    ///
    /// `reuse` turns on the gate's two caches: a plan-wide hash equal to the
    /// last completed pass answers with the findings it recorded, and a
    /// capability whose own check hash is unchanged is left out of `wanted`.
    /// The advisory preview passes `false`, so it always looks at the current
    /// merged text and neither reads nor writes the cache. Runs under the board
    /// guard for its whole length and never awaits.
    fn prepare_drift(&self, id: &str, reuse: bool) -> Result<DriftPreparation, String> {
        let _guard = self.guard();
        let board = self.load_board()?;
        let Some(entry) = board.plans.iter().find(|entry| entry.id == id) else {
            return Err(unknown(id));
        };
        if entry.status != BoardStatus::Open
            || (entry.spec_deltas.is_empty() && entry.spec_edits.is_empty())
        {
            return Ok(DriftPreparation::Nothing);
        }
        let openspec_dir = self.openspec_dir();
        if archive::already_archived(&openspec_dir, id) {
            return Ok(DriftPreparation::Nothing);
        }
        let hash = drift_hash(entry);
        if reuse && entry.drift_hash.as_deref() == Some(hash.as_str()) {
            return Ok(DriftPreparation::Recorded(open_finding_reasons(entry, id)));
        }
        let plan = self.load_plan(id)?;
        let resolved = Schema::resolve(&openspec_dir, Some(&entry.schema))?;
        let prepared = archive::prepare_close(
            &openspec_dir,
            id,
            &plan,
            &resolved,
            Self::spec_changes_of(entry),
            &entry.sections,
            &today(),
        )?;
        let mut wanted: Vec<DriftInput> = Vec::new();
        let mut current: Vec<(String, String)> = Vec::new();
        for (capability, before, after, lines) in &prepared.merged {
            let capability = capability.trim().to_string();
            let check_hash = spec_check_hash(after, lines);
            if !reuse || entry.drift_checked.get(&capability) != Some(&check_hash) {
                wanted.push(DriftInput {
                    capability: capability.clone(),
                    before: before.clone(),
                    after: after.clone(),
                    plan_id: id.to_string(),
                    plan_title: plan.title.clone(),
                    changes: lines.clone(),
                });
            }
            current.push((capability, check_hash));
        }
        Ok(DriftPreparation::Work {
            hash,
            wanted,
            current,
        })
    }

    /// The check phase of the drift pass: one pass per wanted spec, all of them
    /// at the same time, in the order `wanted` lists them.
    ///
    /// `limit` bounds each spec's model call; a pass that did not complete says
    /// so, so a caller that remembers what it checked runs it again. No lock is
    /// held across the awaits.
    async fn check_drift(&self, wanted: Vec<DriftInput>, limit: Duration) -> Vec<DriftCheck> {
        let checker = self.drift_checker.as_deref();
        let results = futures::future::join_all(
            wanted
                .iter()
                .map(|input| run_drift_with_timeout(checker, input, limit)),
        )
        .await;
        wanted
            .into_iter()
            .zip(results)
            .map(|(input, (items, completed))| DriftCheck {
                input,
                items,
                completed,
            })
            .collect()
    }

    /// The advisory contradiction preview `plan_create` and `plan_update`
    /// append when they record spec changes.
    ///
    /// Runs the same prepare and check phases as the close-time drift pass,
    /// each spec bounded by [`DRIFT_PREVIEW_TIMEOUT`], and persists nothing: no
    /// finding, no per-spec check hash, no plan-wide hash. One line per finding
    /// naming the capability, the kind, the contradicted statement and why,
    /// plus one line for a spec whose check did not finish. Empty when the plan
    /// is not open, carries no spec changes, or nothing was found — and empty
    /// on a prepare error, because the preview never refuses the plan tool that
    /// calls it. The close-time drift pass stays the authority.
    pub async fn drift_preview(&self, id: &str) -> Vec<String> {
        self.drift_preview_with_timeout(id, DRIFT_PREVIEW_TIMEOUT)
            .await
    }

    /// Start the advisory drift preview in the background and return at once.
    ///
    /// Returns `false` — and starts nothing — when no notice sink is wired or
    /// there is no tokio runtime to run it on; the caller then runs the
    /// synchronous [`PlanBoard::drift_preview`]. Otherwise the plan's preview
    /// generation moves up by one and a task runs the same preview with the
    /// close's [`DRIFT_CALL_TIMEOUT`]: nobody waits for it, so it gets the
    /// longer limit. When the task finishes it delivers one notice, keyed
    /// `spec-drift-preview:{id}:{generation}` so every run's key is new to a
    /// notice loop that drops a key it already delivered — unless a newer
    /// preview of the same plan started meanwhile (the older one stays
    /// silent) or the preview found nothing (silence means nothing was found).
    ///
    /// Like the synchronous preview it persists nothing. Neither the
    /// generation lock nor the board guard is held across an await.
    pub fn start_drift_preview(self: &Arc<Self>, id: &str) -> bool {
        let Some(sink) = self.drift_notice.clone() else {
            return false;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return false;
        };
        let generation = {
            let mut generations = self
                .preview_generation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let next = generations.entry(id.to_string()).or_insert(0);
            *next += 1;
            *next
        };
        let board = Arc::clone(self);
        let id = id.to_string();
        runtime.spawn(async move {
            let lines = board
                .drift_preview_with_timeout(&id, DRIFT_CALL_TIMEOUT)
                .await;
            let newest = board
                .preview_generation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&id)
                .copied();
            if newest != Some(generation) || lines.is_empty() {
                return;
            }
            sink.notice(
                format!("spec-drift-preview:{id}:{generation}"),
                drift_preview_notice(&id, &lines),
            )
            .await;
        });
        true
    }

    /// [`PlanBoard::drift_preview`] with the per-spec time limit supplied by the
    /// caller.
    async fn drift_preview_with_timeout(&self, id: &str, limit: Duration) -> Vec<String> {
        let wanted = match self.prepare_drift(id, false) {
            Ok(DriftPreparation::Work { wanted, .. }) => wanted,
            Ok(_) => return Vec::new(),
            Err(error) => {
                eprintln!("spec drift preview for plan {id} skipped: {error}");
                return Vec::new();
            }
        };
        let mut lines = Vec::new();
        for check in self.check_drift(wanted, limit).await {
            for item in check.items {
                lines.push(format!(
                    "{} ({}): \"{}\" — {}",
                    item.capability,
                    drift_kind_words(item.kind),
                    item.excerpt,
                    item.explanation
                ));
            }
            if !check.completed {
                lines.push(format!(
                    "{}: the check did not finish in time; the close re-checks it",
                    check.input.capability
                ));
            }
        }
        lines
    }

    /// The merged text of every capability this plan's close would write; for
    /// an already archived plan, the text already on disk.
    fn merged_spec_texts(&self, entry: &BoardEntry) -> Result<BTreeMap<String, String>, String> {
        let openspec_dir = self.openspec_dir();
        let mut out = BTreeMap::new();
        if entry.spec_deltas.is_empty() && entry.spec_edits.is_empty() {
            return Ok(out);
        }
        if !archive::already_archived(&openspec_dir, &entry.id) {
            let plan = self.load_plan(&entry.id)?;
            let resolved = Schema::resolve(&openspec_dir, Some(&entry.schema))?;
            let prepared = archive::prepare_close(
                &openspec_dir,
                &entry.id,
                &plan,
                &resolved,
                Self::spec_changes_of(entry),
                &entry.sections,
                &today(),
            )?;
            for (capability, _, after, _) in prepared.merged {
                out.insert(capability.trim().to_string(), after);
            }
            return Ok(out);
        }
        let touched: BTreeSet<String> = entry
            .spec_deltas
            .iter()
            .map(|delta| delta.capability.trim().to_string())
            .chain(
                entry
                    .spec_edits
                    .iter()
                    .map(|edit| edit.capability.trim().to_string()),
            )
            .collect();
        for capability in touched {
            if let Some(text) = self.capability_spec(&capability)? {
                out.insert(capability, text);
            }
        }
        Ok(out)
    }

    /// Wire the memory store the PLAN:/BUG: capture on close writes to.
    pub fn with_memory(mut self, store: Arc<dyn MemoryStoreTrait>) -> Self {
        self.memory = Some(store);
        self
    }

    /// Wire the knowledge files the BUG: capture lands in.
    pub fn with_knowledge(mut self, knowledge: Arc<KnowledgeStore>) -> Self {
        self.knowledge = Some(knowledge);
        self
    }

    /// Wire the code graph the `bug_fixing` regression-test gate resolves in.
    pub fn with_codegraph(mut self, graph: Arc<CodeGraph>) -> Self {
        self.codegraph = Some(graph);
        self
    }

    /// Enable or disable the durable-knowledge close gate with the external
    /// lead attachment. Every close path observes the same atomic setting.
    pub fn set_external_lead_attached(&self, attached: bool) {
        self.external_lead_attached.store(attached, Ordering::Release);
    }

    /// Replace the observer called after a successful worker-visible plan edit.
    /// The observer runs after the board guard has been released.
    pub fn set_edit_observer(&self, observer: Box<EditObserver>) {
        let mut slot = self
            .edit_observer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(Arc::from(observer));
    }

    /// The memory store, for the `plan_create` recall rider.
    pub fn memory(&self) -> Option<&Arc<dyn MemoryStoreTrait>> {
        self.memory.as_ref()
    }

    /// Every board plan: open ones first (oldest first), then closed and
    /// abandoned ones, most recently closed first. A plan whose file cannot
    /// be read is skipped.
    pub fn list(&self) -> Result<Vec<BoardPlan>, String> {
        let _guard = self.guard();
        let mut open = Vec::new();
        let mut done = Vec::new();
        for entry in self.load_board()?.plans {
            let Ok(plan) = self.load_plan(&entry.id) else {
                continue;
            };
            let view = board_plan(&entry, &plan);
            if entry.status == BoardStatus::Open {
                open.push(view);
            } else {
                done.push(view);
            }
        }
        done.sort_by_key(|b| std::cmp::Reverse(b.closed_at_ms));
        open.extend(done);
        Ok(open)
    }

    /// One board plan.
    pub fn get(&self, id: &str) -> Result<BoardPlan, String> {
        let _guard = self.guard();
        let (entry, plan) = self.load(id)?;
        Ok(board_plan(&entry, &plan))
    }

    /// The plan file's markdown, for display.
    pub fn read_markdown(&self, id: &str) -> Result<String, String> {
        let _guard = self.guard();
        self.load(id)?;
        std::fs::read_to_string(self.plans_dir.join(format!("{id}.md")))
            .map_err(|e| format!("could not read plan {id}: {e}"))
    }

    /// Advisory OpenSpec reminders for capabilities touched by the plan's
    /// steps but absent from its deltas. Metadata problems suppress only the
    /// reminder; they never refuse plan creation or update.
    pub fn spec_reminders(&self, plan: &BoardPlan) -> Vec<String> {
        let specs_dir = self.specs_dir();
        let capabilities = Capability::load_all(&specs_dir).unwrap_or_default();
        let paths: Vec<String> = plan
            .steps
            .iter()
            .flat_map(|step| step_paths(&step.text))
            .collect();
        capabilities
            .into_iter()
            .filter(|capability| {
                specs_dir
                    .join(&capability.name)
                    .join("spec.md")
                    .is_file()
            })
            .filter(|capability| {
                paths.iter().any(|path| capability.matches(path))
                    && !plan
                        .spec_deltas
                        .iter()
                        .any(|delta| delta.capability == capability.name)
            })
            .map(|capability| {
                format!(
                    "Spec reminder: this plan touches {} (.coding/openspec/specs/{}/spec.md) but changes none of its requirements.",
                    capability.name, capability.name
                )
            })
            .collect()
    }

    /// Advisory ownership lines for the source files a plan's steps name.
    ///
    /// One `Ownership warning:` line per file under a configured `source_roots`
    /// directory that no capability's `governed_files` entry owns and no
    /// `ungoverned` entry exempts. Best effort: with no `source_roots`
    /// configured, or a config that cannot be read, there is nothing to warn
    /// about, so the advisory never refuses a plan.
    pub fn ownership_warnings(&self, steps: &[String]) -> Vec<String> {
        let Ok(config) = OpenSpecConfig::load(&self.openspec_dir()) else {
            return Vec::new();
        };
        let paths: Vec<String> = steps.iter().flat_map(|text| step_paths(text)).collect();
        ownership::unowned_among(&config, &paths)
            .into_iter()
            .map(|path| {
                format!(
                    "Ownership warning: {path} is owned by no capability — add it to \
                     governed_files or ungoverned in .coding/openspec/config.yaml."
                )
            })
            .collect()
    }

    /// The strict-ownership refusal for the files `steps` name.
    ///
    /// Off by default: `strict_ownership` turns the advisory line that rides a
    /// plan result into a refusal, so a project may build its ownership map
    /// first. A malformed config is an error here, as it is in the spec-impact
    /// gate.
    fn ownership_gate(&self, steps: &[String]) -> Result<(), String> {
        let config = OpenSpecConfig::load(&self.openspec_dir())?;
        if !config.strict_ownership {
            return Ok(());
        }
        let paths: Vec<String> = steps.iter().flat_map(|text| step_paths(text)).collect();
        let unowned = ownership::unowned_among(&config, &paths);
        if unowned.is_empty() {
            return Ok(());
        }
        Err(if unowned.len() == 1 {
            format!(
                "ownership: {} is owned by no capability. Add it to a capability's \
                 governed_files (globs like 'dir/**' work) or to 'ungoverned' in \
                 .coding/openspec/config.yaml, then retry",
                unowned[0]
            )
        } else {
            format!(
                "ownership: {} are owned by no capability. Add them to a capability's \
                 governed_files (globs like 'dir/**' work) or to 'ungoverned' in \
                 .coding/openspec/config.yaml, then retry",
                unowned.join(", ")
            )
        })
    }

    /// Create an open plan and write its plan file. An `## Acceptance
    /// scenarios` section written into the context joins the plan's
    /// acceptance scenarios instead of being escaped into the context.
    pub fn create(&self, draft: PlanDraft) -> Result<BoardPlan, String> {
        self.create_with_sections(draft, BTreeMap::new())
    }

    /// Create a plan with additional artifacts for its resolved OpenSpec schema.
    /// Existing callers use [`create`](Self::create), which supplies no sections.
    pub fn create_with_sections(
        &self,
        draft: PlanDraft,
        sections: BTreeMap<String, String>,
    ) -> Result<BoardPlan, String> {
        let title = collapse_whitespace(&draft.title);
        let goal = draft.goal.trim();
        let steps = clean_steps(&draft.steps);
        let (context, lifted) = lift_acceptance(&draft.context);
        if title.is_empty() || goal.is_empty() || context.is_empty() {
            return Err("a plan needs a title, a goal, and a context".to_string());
        }
        if steps.is_empty() {
            return Err("a plan needs at least one step".to_string());
        }
        let bug = draft
            .bug
            .as_deref()
            .map(collapse_whitespace)
            .filter(|b| !b.is_empty());
        if draft.kind == PlanKind::BugFixing && bug.is_none() {
            return Err("a bug_fixing plan needs the bug symptom".to_string());
        }
        // The same resumability bar create_plan applies. A board plan's steps
        // are real work (no locked bug skeleton), so every kind gets the
        // step check.
        let mut issues: Vec<String> = Vec::new();
        let thin: Vec<String> = context_issue(&context, draft.kind, None)
            .into_iter()
            .chain(step_issue(&steps, false))
            .collect();
        if !thin.is_empty() {
            issues.push(resumability_gate_error(
                "plan too thin to resume from",
                &thin,
            ));
        }
        // Every gate's issues land in ONE refusal: returning at the first
        // failure made the lead pay a whole-plan rewrite per gate (plan
        // f189c640). A gate whose input an earlier failure makes meaningless
        // is skipped: the spec-impact check reads the applied spec deltas, so
        // an invalid delta set skips it — the delta issue already names the
        // fix, and re-reporting it as a missing impact would be noise.
        let mut deltas_valid = true;
        if let Err(error) = self.validate_spec_deltas(&draft.spec_deltas) {
            issues.push(error);
            deltas_valid = false;
        }
        if let Err(error) = self.validate_spec_edits(&draft.spec_edits, &draft.spec_deltas) {
            issues.push(error);
        }
        // The spec-impact gate (2026-11-05): a plan touching a
        // capability's governed files carries a delta for it or an
        // explicit no-impact declaration — and that declaration needs a
        // reason.
        let no_spec_impact = match draft.no_spec_impact.as_deref().map(str::trim) {
            Some("") => {
                issues.push("the no-spec-impact declaration needs a reason".to_string());
                None
            }
            declared => declared.map(str::to_string),
        };
        if deltas_valid {
            match self.spec_impact_issues(
                &steps,
                &draft.spec_deltas,
                &draft.spec_deltas,
                no_spec_impact.is_some(),
            ) {
                Ok(impact) if !impact.is_empty() => {
                    issues.push(resumability_gate_error("spec impact not covered", &impact))
                }
                Ok(_) => {}
                Err(error) => issues.push(error),
            }
        }
        // The ownership check (2026-12-04): a file under a source root that no
        // capability owns is a warning by default, a refusal in strict mode.
        if let Err(error) = self.ownership_gate(&steps) {
            issues.push(error);
        }
        if !issues.is_empty() {
            return Err(issues.join("\n\n"));
        }
        let resolved = Schema::resolve(&self.openspec_dir(), None)?;
        let _guard = self.guard();
        let mut board = self.load_board()?;
        let id = self.fresh_id(&board);
        let mut plan = PlanFile::new(
            title,
            escape_section_markers(goal),
            escape_section_markers(&context),
            steps,
        );
        plan.kind = draft.kind;
        for interface in &draft.interfaces {
            let interface = collapse_whitespace(interface);
            if !interface.is_empty() {
                push_line(&mut plan.interfaces, format!("- {}: {interface}", today()));
            }
        }
        add_scenarios(&mut plan, draft.acceptance.iter().chain(&lifted));
        plan.bug_symptom = bug.filter(|_| draft.kind == PlanKind::BugFixing);
        if let Some(reason) = &no_spec_impact {
            push_line(
                &mut plan.decisions,
                format!("- {}: no spec impact: {reason}", today()),
            );
        }
        let entry = BoardEntry {
            id: id.clone(),
            status: BoardStatus::Open,
            created_at_ms: now_ms(),
            closed_at_ms: None,
            report_path: None,
            abandon_reason: None,
            spec_deltas: draft.spec_deltas,
            spec_edits: draft.spec_edits,
            spec_findings: Vec::new(),
            drift_hash: None,
            drift_checked: BTreeMap::new(),
            schema: resolved.schema.reference(),
            sections,
            no_spec_impact,
            declared_spec_edits: Vec::new(),
            backfills: Vec::new(),
            lead_check: None,
            closing_verification: None,
        };

        self.validate_artifacts(&resolved, &plan, &entry.spec_deltas, &entry.sections)?;
        std::fs::create_dir_all(&self.plans_dir).map_err(|e| e.to_string())?;
        self.save_plan(&id, &plan, &entry)?;
        let view = board_plan(&entry, &plan);
        board.plans.push(entry);
        self.save_board(&board)?;
        Ok(view)
    }

    /// The project's backlog file (`.coding/backlog.jsonl`), derived from the
    /// plans dir like every other `.coding` path. The board owns no backlog
    /// state of its own — the kernel store over this file is the one source
    /// of truth, re-read before every mutation.
    fn backlog_file(&self) -> PathBuf {
        self.plans_dir
            .parent()
            .unwrap_or(&self.plans_dir)
            .join("backlog.jsonl")
    }

    /// Finish the "Plan this" handoff after a plan was created: the backlog
    /// item the lead was handed becomes `Done` — its idea now lives as the
    /// plan — and its `plan_id`/`plan_title` record which one. Both writes go
    /// through the guarded table ([`BacklogStore::transition`], then
    /// [`BacklogStore::set_plan_id`], each re-reading the file first, so a
    /// concurrent backlog editor never loses its write): a live `Pending` or
    /// `InFlight` item (the plan_this handoff marks it `InFlight`) links and
    /// finishes; anything else — an unknown id, an already finished item —
    /// changes nothing and returns `false`, so the caller warns instead of
    /// failing the plan. Returns `true` when the item was linked and marked
    /// done.
    pub fn link_backlog_item(&self, backlog_id: &str, plan: &BoardPlan) -> bool {
        let mut store = BacklogStore::open(self.backlog_file());
        if !store.transition(
            backlog_id,
            BacklogStatus::Done,
            Some(format!("planned as {}", plan.title)),
        ) {
            return false;
        }
        store.set_plan_id(backlog_id, Some(&plan.id), Some(&plan.title))
    }

    /// Edit an open plan: append context, record a decision, add steps,
    /// acceptance scenarios, or OpenSpec deltas, set the regression test or the landed-design
    /// flag. As in [`create`](Self::create), an `## Acceptance scenarios`
    /// section in the appended context joins the acceptance scenarios.
    pub fn update(&self, id: &str, edit: PlanEdit) -> Result<BoardPlan, String> {
        self.update_with_sections(id, edit, None)
    }

    /// Edit a plan and merge additional schema artifacts. An empty section
    /// removes an optional artifact; required artifacts still fail validation.
    pub fn update_with_sections(
        &self,
        id: &str,
        mut edit: PlanEdit,
        sections: Option<BTreeMap<String, String>>,
    ) -> Result<BoardPlan, String> {
        let guard = self.guard();
        let (mut entry, mut plan) = self.load(id)?;
        require_open(&entry)?;
        let resolved = Schema::resolve(&self.openspec_dir(), Some(&entry.schema))?;
        let notify_context = edit.context_append.is_some();
        let notify_decision = edit.decision.is_some();
        let notify_interface = edit.interface.is_some();
        let notify_steps = !edit.add_steps.is_empty();
        let notify_sections = sections.as_ref().is_some_and(|updates| !updates.is_empty());
        let sections_changed = sections.is_some();
        if let Some(updates) = sections {
            for (artifact, text) in updates {
                if text.trim().is_empty() {
                    entry.sections.remove(&artifact);
                } else {
                    entry.sections.insert(artifact, text);
                }
            }
        }
        let added_steps = clean_steps(&edit.add_steps);
        // A plan_update may declare no spec impact for the steps it adds,
        // exactly as plan_create does: the reason exempts those steps from
        // the governed-file gate below and is recorded as a decision.
        let no_spec_impact = match edit.no_spec_impact.as_deref().map(str::trim) {
            Some("") => {
                return Err("the no-spec-impact declaration needs a reason".to_string());
            }
            declared => declared.map(str::to_string),
        };
        if let Some(reason) = &no_spec_impact {
            entry.no_spec_impact = Some(reason.clone());
        }
        // A revision sent as `added` for a requirement this plan already
        // added or modified applies as `modified`: left as `added` it would
        // collide with the plan's own delta and be refused as existing.
        self.fold_plan_revisions(&entry.spec_deltas, &mut edit.spec_deltas);
        let combined_deltas = {
            let mut combined = entry.spec_deltas.clone();
            combined.extend(edit.spec_deltas.iter().cloned());
            combined
        };
        if !edit.spec_deltas.is_empty() || !added_steps.is_empty() {
            let combined = combined_deltas.clone();
            if !edit.spec_deltas.is_empty() {
                self.validate_spec_deltas(&combined)?;
                // A requirement this plan already changed may move again, but
                // the version it replaces needs a recorded reason now, while
                // the lead still knows it.
                self.revision_gate(&entry.spec_deltas, &edit.spec_deltas)?;
            }
            // The spec-impact gate also covers steps added after
            // creation: a governed file named by a new step needs a
            // delta or the plan's explicit no-impact declaration.
            let issues = self.spec_impact_issues(
                &added_steps,
                &combined,
                &edit.spec_deltas,
                entry.no_spec_impact.is_some(),
            )?;
            if !issues.is_empty() {
                return Err(resumability_gate_error("spec impact not covered", &issues));
            }
            // Steps added later are checked like at creation: an unowned file
            // warns, and strict mode refuses the update.
            self.ownership_gate(&added_steps)?;
        }
        self.validate_spec_edits(&edit.spec_edits, &combined_deltas)?;
        let (extra, lifted) = lift_acceptance(edit.context_append.as_deref().unwrap_or(""));
        if !extra.is_empty() {
            plan.context = format!("{}\n\n{}", plan.context, escape_section_markers(&extra));
        }
        let acceptance_changed =
            add_scenarios(&mut plan, edit.add_acceptance.iter().chain(&lifted));
        if let Some(reason) = &no_spec_impact {
            push_line(
                &mut plan.decisions,
                format!("- {}: no spec impact: {reason}", today()),
            );
        }
        if let Some(decision) = edit.decision.as_deref().map(collapse_whitespace) {
            if !decision.is_empty() {
                push_line(&mut plan.decisions, format!("- {}: {decision}", today()));
            }
        }
        if let Some(interface) = edit.interface.as_deref().map(collapse_whitespace) {
            if !interface.is_empty() {
                push_line(&mut plan.interfaces, format!("- {}: {interface}", today()));
            }
        }
        if let Some(note) = edit.progress_note.as_deref().map(collapse_whitespace) {
            if !note.is_empty() {
                push_line(&mut plan.progress, format!("- {}: {note}", today()));
            }
        }
        for text in added_steps {
            let index = plan.steps.len();
            plan.steps.push(crate::app::workflow::Step {
                index,
                header: crate::memory::plan_format::extract_bold_header(&text),
                text,
                done: false,
            });
        }
        if let Some(test) = edit.regression_test.as_deref().map(collapse_whitespace) {
            if !test.is_empty() {
                plan.regression_test = Some(test);
            }
        }
        if edit.landed_design {
            plan.landed_design = true;
        }
        let deltas_changed = !edit.spec_deltas.is_empty();
        let edits_changed = !edit.spec_edits.is_empty();
        entry.spec_deltas.append(&mut edit.spec_deltas);
        entry.spec_edits.append(&mut edit.spec_edits);
        self.validate_artifacts(&resolved, &plan, &entry.spec_deltas, &entry.sections)?;
        self.save_plan(id, &plan, &entry)?;
        // Every new board field must be assigned onto `stored` here as well as
        // added to this condition, or it is lost from board.json (af28001d).
        if deltas_changed || edits_changed || sections_changed || no_spec_impact.is_some() {
            let mut board = self.load_board()?;
            let stored = board
                .plans
                .iter_mut()
                .find(|candidate| candidate.id == id)
                .ok_or_else(|| unknown(id))?;
            stored.spec_deltas = entry.spec_deltas.clone();
            stored.spec_edits = entry.spec_edits.clone();
            stored.sections = entry.sections.clone();
            stored.no_spec_impact = entry.no_spec_impact.clone();
            self.save_board(&board)?;
        }
        let view = board_plan(&entry, &plan);
        let mut changed = Vec::new();
        if notify_context {
            changed.push("context");
        }
        if notify_decision {
            changed.push("decision");
        }
        if notify_interface {
            changed.push("interface");
        }
        if notify_steps {
            changed.push("steps");
        }
        if acceptance_changed {
            changed.push("acceptance");
        }
        if deltas_changed || edits_changed {
            changed.push("spec changes");
        }
        if notify_sections {
            changed.push("sections");
        }
        drop(guard);
        if !changed.is_empty() {
            let observer = self
                .edit_observer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(observer) = observer {
                observer(id, &changed);
            }
        }
        Ok(view)
    }

    /// The worker brief header for `step` (1-based): the plan's title, goal,
    /// kind, bug, context, decisions, interfaces, acceptance scenarios, spec
    /// changes, a step list, and the assigned step's full text. Refuses an unknown,
    /// closed, or abandoned plan, a missing step, and a step that is already
    /// done.
    pub fn brief_for(&self, id: &str, step: usize) -> Result<String, String> {
        let _guard = self.guard();
        let (entry, plan) = self.load(id)?;
        require_open(&entry)?;
        let Some(assigned) = step.checked_sub(1).and_then(|i| plan.steps.get(i)) else {
            return Err(format!(
                "plan {id} has no step {step} (it has {} steps, numbered from 1)",
                plan.steps.len()
            ));
        };
        if assigned.done {
            return Err(format!("step {step} of plan {id} is already done"));
        }
        self.header_text(id, &entry, &plan, step)
    }

    /// The worker view of `step` (1-based) as the plan stands now. Unlike
    /// [`brief_for`](Self::brief_for), this remains available for done steps
    /// and closed or abandoned plans.
    pub fn worker_view(&self, id: &str, step: usize) -> Result<String, String> {
        let _guard = self.guard();
        let (entry, plan) = self.load(id)?;
        self.header_text(id, &entry, &plan, step)
    }

    /// Read a capability's current OpenSpec specification from this board's
    /// OpenSpec directory. A missing capability or spec returns `Ok(None)`.
    pub fn capability_spec(&self, capability: &str) -> Result<Option<String>, String> {
        crate::app::openspec::read_capability_spec(&self.openspec_dir(), capability)
    }

    /// List the known OpenSpec capability names (the folder names under the
    /// `.coding/openspec/specs/` directory), sorted alphabetically.
    /// When the specs directory does not exist, returns an empty vec.
    pub fn capability_names(&self) -> Result<Vec<String>, String> {
        let specs_dir = self.specs_dir();
        if !specs_dir.exists() {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&specs_dir)
            .map_err(|e| format!("read specs dir: {e}"))?
        {
            let entry = entry.map_err(|e| format!("read entry in specs dir: {e}"))?;
            let path = entry.path();
            if path.is_dir() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    names.push(name.to_string());
                }
            }
        }
        names.sort();
        Ok(names)
    }

    fn header_text(
        &self,
        id: &str,
        entry: &BoardEntry,
        plan: &PlanFile,
        step: usize,
    ) -> Result<String, String> {
        let Some(assigned) = step.checked_sub(1).and_then(|i| plan.steps.get(i)) else {
            return Err(format!(
                "plan {id} has no step {step} (it has {} steps, numbered from 1)",
                plan.steps.len()
            ));
        };
        let mut out = format!(
            "# Plan: {} ({id})\nGoal: {}\nKind: {}\n",
            plan.title, plan.goal, plan.kind
        );
        if let Some(bug) = &plan.bug_symptom {
            out.push_str(&format!("Bug symptom: {bug}\n"));
        }
        out.push_str(PLAN_READ_TOOL_GUIDANCE);
        out.push('\n');
        out.push_str(&format!("\n## Context\n{}\n", plan.context));
        if let Some(decisions) = &plan.decisions {
            out.push_str(&format!("\n## Decisions\n{decisions}\n"));
        }
        if let Some(interfaces) = &plan.interfaces {
            out.push_str(&format!("\n## Interfaces\n{interfaces}\n"));
            out.push_str(
                "\nFollow these interface contracts exactly. If one is wrong or insufficient, \
                 message the lead instead of changing it.\n",
            );
        }
        if let Some(acceptance) = &plan.acceptance {
            out.push_str(&format!("\n## Acceptance scenarios\n{acceptance}\n"));
            out.push_str(
                "\nThe lead verifies these observable outcomes on the integrated result.\n",
            );
        }
        out.push_str(&self.worker_context(entry)?);
        out.push_str(&render_spec_changes(&entry.spec_deltas, &entry.spec_edits));
        for (artifact, text) in &entry.sections {
            out.push_str(&format!("\n## {artifact}\n\n{}\n", text.trim()));
        }
        out.push_str("\n## Steps\n");
        for s in &plan.steps {
            let mark = if s.done { 'x' } else { ' ' };
            let label = s.header.as_deref().unwrap_or(&s.text);
            let here = if s.index + 1 == step {
                "  <- your step"
            } else {
                ""
            };
            out.push_str(&format!(
                "- [{mark}] {}. {}{here}\n",
                s.index + 1,
                clip(label, 100)
            ));
        }
        out.push_str(&format!("\n## Your step ({step})\n{}\n", assigned.text));
        out.push_str(&format!(
            "\nYou are working on step {step} of plan {} ({id}); other steps are handled separately.\n",
            plan.title
        ));
        Ok(out)
    }

    /// Return the schema artifacts that still block implementation dispatch.
    /// An empty vector means the recorded schema's `apply.requires` is met.
    pub fn dispatch_blockers(&self, id: &str) -> Result<Vec<String>, String> {
        let _guard = self.guard();
        let (entry, plan) = self.load(id)?;
        require_open(&entry)?;
        let resolved = Schema::resolve(&self.openspec_dir(), Some(&entry.schema))?;
        Ok(self.artifact_blockers(
            &resolved,
            &plan,
            &entry.spec_deltas,
            &entry.sections,
            &resolved.schema.apply.requires,
        ))
    }

    /// The contract gate for dispatching `step0` (0-based): every OTHER step
    /// of the plan in `in_flight_steps` (0-based steps with an open task)
    /// that shares a file path with `step0` needs that path in the plan's
    /// `## Interfaces`. The step itself is ignored, so re-dispatching it
    /// never trips the gate against itself.
    pub fn contract_gate(
        &self,
        id: &str,
        step0: usize,
        in_flight_steps: &[usize],
    ) -> Result<(), String> {
        let _guard = self.guard();
        let (_, plan) = self.load(id)?;
        let Some(target) = plan.steps.get(step0) else {
            return Ok(());
        };
        let mine = step_paths(&target.text);
        if mine.is_empty() {
            return Ok(());
        }
        let contracts = plan.interfaces.as_deref().unwrap_or("").replace('\\', "/");
        let mut others: Vec<usize> = in_flight_steps
            .iter()
            .copied()
            .filter(|&o| o != step0)
            .collect();
        others.sort_unstable();
        others.dedup();
        for other in others {
            let Some(other_step) = plan.steps.get(other) else {
                continue;
            };
            let theirs = step_paths(&other_step.text);
            let uncovered: Vec<&String> = mine
                .iter()
                .filter(|p| theirs.contains(p) && !contracts.contains(p.as_str()))
                .collect();
            if !uncovered.is_empty() {
                let paths = uncovered
                    .iter()
                    .map(|p| format!("`{p}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "step {} shares {paths} with step {}, which is already in flight, and the \
                     plan's Interfaces record no contract for it. Call plan_update with \
                     `interface` (exports, signatures, data shapes, file ownership) first, then \
                     dispatch again.",
                    step0 + 1,
                    other + 1
                ));
            }
        }
        Ok(())
    }

    /// Append the final "Integration check" step unless the plan already has
    /// one (done or not), recording in `## Decisions` that it was added
    /// because `parallel_steps` (0-based) ran in parallel. `Ok(true)` when
    /// the step was added. Every step must be done before the plan closes,
    /// so this blocks the close until the combined result is verified.
    pub fn ensure_integration_step(
        &self,
        id: &str,
        parallel_steps: &[usize],
    ) -> Result<bool, String> {
        let _guard = self.guard();
        let (entry, mut plan) = self.load(id)?;
        require_open(&entry)?;
        if plan
            .steps
            .iter()
            .any(|s| s.header.as_deref() == Some(INTEGRATION_HEADER))
        {
            return Ok(false);
        }
        let index = plan.steps.len();
        let text = INTEGRATION_STEP.to_string();
        plan.steps.push(crate::app::workflow::Step {
            index,
            header: crate::memory::plan_format::extract_bold_header(&text),
            text,
            done: false,
        });
        let mut numbers: Vec<String> = parallel_steps.iter().map(|s| (s + 1).to_string()).collect();
        numbers.dedup();
        push_line(
            &mut plan.decisions,
            format!(
                "- {}: added step {} (Integration check) because steps {} ran in parallel",
                today(),
                index + 1,
                numbers.join(" and ")
            ),
        );
        self.save_plan(id, &plan, &entry)?;
        Ok(true)
    }

    /// `(plan_id, 0-based step)` for each open plan whose undone Integration
    /// check step is the only step left: every other step is done. A passing
    /// lead check that contains all of such a plan's merges ticks the step
    /// (plan 9d256baa step 6). A plan with two undone Integration check steps,
    /// or a board or plan file that cannot be read, lists nothing.
    pub fn open_integration_steps(&self) -> Vec<(String, usize)> {
        let _guard = self.guard();
        let Ok(board) = self.load_board() else {
            return Vec::new();
        };
        let mut ready = Vec::new();
        for entry in board.plans.iter().filter(|e| e.status == BoardStatus::Open) {
            let Ok(plan) = self.load_plan(&entry.id) else {
                continue;
            };
            let mut undone = plan.steps.iter().enumerate().filter(|(_, s)| !s.done);
            if let (Some((index, step)), None) = (undone.next(), undone.next()) {
                if step.header.as_deref() == Some(INTEGRATION_HEADER) {
                    ready.push((entry.id.clone(), index));
                }
            }
        }
        ready
    }

    /// Mark `step` (0-based) done and append `outcome_line` to `## Progress`.
    /// `Ok(false)` when the step was already done.
    pub fn tick(&self, id: &str, step: usize, outcome_line: &str) -> Result<bool, String> {
        let _guard = self.guard();
        let (entry, mut plan) = self.load(id)?;
        require_open(&entry)?;
        let number = step + 1;
        let Some(target) = plan.steps.get_mut(step) else {
            return Err(format!("plan {id} has no step {number}"));
        };
        if target.done {
            return Ok(false);
        }
        target.done = true;
        let outcome = collapse_whitespace(outcome_line);
        push_line(
            &mut plan.progress,
            format!("- {} step {number} done: {outcome}", today()),
        );
        self.save_plan(id, &plan, &entry)?;
        Ok(true)
    }

    /// Reopen `step` (0-based), noting why in `## Progress`. A closed plan
    /// reopens with it. `Ok(false)` when the step was not done.
    pub fn untick(&self, id: &str, step: usize, note: &str) -> Result<bool, String> {
        let _guard = self.guard();
        let mut board = self.load_board()?;
        let mut plan = self.load_plan(id)?;
        let Some(entry) = board.plans.iter_mut().find(|e| e.id == id) else {
            return Err(unknown(id));
        };
        if entry.status == BoardStatus::Abandoned {
            return Err(format!("plan {id} was abandoned"));
        }
        let number = step + 1;
        let Some(target) = plan.steps.get_mut(step) else {
            return Err(format!("plan {id} has no step {number}"));
        };
        if !target.done {
            return Ok(false);
        }
        target.done = false;
        let note = collapse_whitespace(note);
        push_line(
            &mut plan.progress,
            format!("- {} step {number} reopened: {note}", today()),
        );
        self.save_plan(id, &plan, entry)?;
        if entry.status == BoardStatus::Closed {
            entry.status = BoardStatus::Open;
            entry.closed_at_ms = None;
            entry.report_path = None;
            self.save_board(&board)?;
        }
        Ok(true)
    }

    /// Record a passing lead check at `tip` holding `merges` on an open plan.
    /// `Ok(false)` when the same pass (same tip, same merge set) is already
    /// recorded; `Ok(true)` when it was stored and noted in Progress.
    pub fn record_lead_check(
        &self,
        id: &str,
        tip: &str,
        merges: &[String],
    ) -> Result<bool, String> {
        let _guard = self.guard();
        let mut board = self.load_board()?;
        let mut plan = self.load_plan(id)?;
        let Some(entry) = board.plans.iter_mut().find(|e| e.id == id) else {
            return Err(unknown(id));
        };
        require_open(entry)?;
        let tip = tip.trim().to_string();
        if let Some(existing) = &entry.lead_check {
            if existing.tip == tip && same_merge_set(&existing.merges, merges) {
                return Ok(false);
            }
        }
        push_line(
            &mut plan.progress,
            format!(
                "- {} lead check passed at {} with {} merge(s) of this plan in it",
                today(),
                take_chars(&tip, 8),
                merges.len()
            ),
        );
        entry.lead_check = Some(LeadCheckPass {
            tip,
            merges: merges.to_vec(),
            at_ms: now_ms(),
        });
        self.save_plan(id, &plan, entry)?;
        self.save_board(&board)?;
        Ok(true)
    }

    /// Record the lead's closing verification of the integrated tree, with the
    /// plan's landed `merges` it was made on. The text is trimmed and
    /// whitespace-collapsed and refused below [`CLOSING_VERIFICATION_MIN_CHARS`]
    /// characters.
    pub fn record_closing_verification(
        &self,
        id: &str,
        text: &str,
        merges: &[String],
    ) -> Result<(), String> {
        let _guard = self.guard();
        let mut board = self.load_board()?;
        let mut plan = self.load_plan(id)?;
        let Some(entry) = board.plans.iter_mut().find(|e| e.id == id) else {
            return Err(unknown(id));
        };
        require_open(entry)?;
        let text = collapse_whitespace(text);
        if text.chars().count() < CLOSING_VERIFICATION_MIN_CHARS {
            return Err(format!(
                "closing_verification needs at least {CLOSING_VERIFICATION_MIN_CHARS} characters: say which user scenarios you ran end to end on the integrated tree and what you saw"
            ));
        }
        push_line(
            &mut plan.progress,
            format!(
                "- {} closing verification recorded: {}",
                today(),
                clip(&text, 200)
            ),
        );
        entry.closing_verification = Some(ClosingVerification {
            text,
            merges: merges.to_vec(),
            at_ms: now_ms(),
        });
        self.save_plan(id, &plan, entry)?;
        self.save_board(&board)?;
        Ok(())
    }

    /// Whether `plan_id` waits only on a lead check: it is open, every step is
    /// done except at most its Integration check step, the lead-check gate
    /// applies to it per `evidence`, and no recorded pass covers its merges.
    /// Any read error is false.
    pub fn awaits_lead_check(&self, id: &str, evidence: &CloseEvidence) -> bool {
        let _guard = self.guard();
        let Ok((entry, plan)) = self.load(id) else {
            return false;
        };
        if entry.status != BoardStatus::Open {
            return false;
        }
        let mut undone = plan.steps.iter().filter(|s| !s.done);
        let only_integration = match undone.next() {
            None => true,
            Some(step) => {
                step.header.as_deref() == Some(INTEGRATION_HEADER) && undone.next().is_none()
            }
        };
        if !only_integration || lead_check_exemption(&plan, evidence).is_some() {
            return false;
        }
        !entry
            .lead_check
            .as_ref()
            .is_some_and(|pass| same_merge_set(&pass.merges, &evidence.merges))
    }

    /// Evaluate both close gates against the plan's stored evidence: the
    /// `## Close gates` report lines when every gate passes, or one refusal
    /// reason per unsatisfied gate (lead check first).
    fn close_gates(
        &self,
        plan: &PlanFile,
        entry: &BoardEntry,
        evidence: &CloseEvidence,
    ) -> Result<Vec<String>, Vec<String>> {
        let mut reasons = Vec::new();
        let mut lines = Vec::new();
        let n = evidence.merges.len();
        match lead_check_exemption(plan, evidence) {
            Some(reason) => lines.push(format!("- Lead check: not required: {reason}.")),
            None => match &entry.lead_check {
                Some(pass) if same_merge_set(&pass.merges, &evidence.merges) => {
                    lines.push(format!(
                        "- Lead check: passed at {} with all {n} merge(s) of this plan in it.",
                        take_chars(&pass.tip, 8)
                    ));
                }
                Some(pass) => reasons.push(format!(
                    "the passing lead check recorded at {} does not hold the plan's current {n} merge(s): run team_run_checks with no worker_id again",
                    take_chars(&pass.tip, 8)
                )),
                None => reasons.push(format!(
                    "no passing lead check covers this plan's {n} merge(s) yet: run team_run_checks with no worker_id (Mnemo starts it itself after the merge that leaves only the lead check missing); its pass is recorded here and the close is retried"
                )),
            },
        }
        let external = self.external_lead_attached.load(Ordering::Acquire);
        match closing_verification_exemption(plan, evidence, external) {
            Some(reason) => lines.push(format!("- Closing verification: not required: {reason}.")),
            None => match &entry.closing_verification {
                Some(verification) if same_merge_set(&verification.merges, &evidence.merges) => {
                    lines.push(format!("- Closing verification: {}", verification.text));
                }
                Some(_) => reasons.push(
                    "the closing verification was recorded before the latest merge: verify the integrated tree again and record it with plan_step_done closing_verification".to_string(),
                ),
                None => reasons.push(
                    "no closing verification is recorded: re-run the user's scenarios and the plan's acceptance scenarios end to end on the integrated tree, then call plan_step_done with plan_id and closing_verification saying what you exercised and what you saw (passing tests alone are not a verification)".to_string(),
                ),
            },
        }
        if reasons.is_empty() {
            Ok(lines)
        } else {
            Err(reasons)
        }
    }

    /// Close the plan when every step is done, the ledger's team review
    /// passes, and the kind gates hold: write the review report, mark the
    /// plan closed, and capture the PLAN:/BUG: digests. Closing an already
    /// closed plan reports its existing report.
    pub async fn try_close(&self, id: &str, ledger: &dyn TeamLedger) -> CloseOutcome {
        let (entry, plan) = {
            let _guard = self.guard();
            match self.load(id) {
                Ok(loaded) => loaded,
                Err(reason) => {
                    return CloseOutcome::Blocked {
                        reasons: vec![reason],
                    }
                }
            }
        };
        match entry.status {
            BoardStatus::Closed => {
                return CloseOutcome::Closed {
                    report_path: entry.report_path.unwrap_or_default(),
                    retired_notes: 0,
                    knowledge_nudge: false,
                    spec_changes: Vec::new(),
                    spec_commit: None,
                };
            }
            BoardStatus::Abandoned => {
                return CloseOutcome::Blocked {
                    reasons: vec![format!("plan {id} was abandoned")],
                };
            }
            BoardStatus::Open => {}
        }
        let undone: Vec<String> = plan
            .steps
            .iter()
            .filter(|s| !s.done)
            .map(|s| {
                let label = s.header.as_deref().unwrap_or(&s.text);
                format!("step {} is not done: {}", s.index + 1, clip(label, 80))
            })
            .collect();
        if !undone.is_empty() {
            return CloseOutcome::NotReady { reasons: undone };
        }
        // No lock is held across the awaits below.
        let report = match ledger.plan_review(id, &plan.title).await {
            PlanReview::Blocked { reasons } => return CloseOutcome::Blocked { reasons },
            PlanReview::Ready { report } => report,
        };
        if !report.trim_start().starts_with("## Verdict: PASS") {
            return CloseOutcome::Blocked {
                reasons: vec!["the team review report does not open with a PASS verdict".into()],
            };
        }
        let mut notes = Vec::new();
        if let Err(reason) = bug_fixing_gate(&plan, self.codegraph.as_ref(), &mut notes).await {
            let reason = reason
                .replace("update_plan", "plan_update")
                .replace("before finish", "before the plan can close");
            return CloseOutcome::Blocked {
                reasons: vec![reason],
            };
        }
        // The close gates: a passing lead check that holds the plan's current
        // merges, and (while an external lead is attached) the lead's closing
        // verification of the integrated tree.
        let evidence = ledger.close_evidence(id).await;
        let gate_lines = match self.close_gates(&plan, &entry, &evidence) {
            Ok(lines) => lines,
            Err(reasons) => return CloseOutcome::Blocked { reasons },
        };
        let report = format!(
            "{}\n\n## Close gates\n{}\n",
            report.trim_end(),
            gate_lines.join("\n")
        );
        // An attached external lead is nudged, never blocked, when a plan
        // established nothing durable: the write belongs to the plan only when
        // the plan taught something the spec, the plan and the code cannot
        // show. A plan whose spec changes already describe the behaviour, and
        // that recorded no decision, settled nothing beyond the spec: it closes
        // silently instead of asking for a record that would only restate it.
        let has_spec_changes = !entry.spec_deltas.is_empty() || !entry.spec_edits.is_empty();
        let spec_carries_the_behaviour = has_spec_changes
            && plan
                .decisions
                .as_deref()
                .is_none_or(|decisions| decisions.trim().is_empty());
        let knowledge_nudge = self.external_lead_attached.load(Ordering::Acquire)
            && matches!(plan.kind, PlanKind::Implementation | PlanKind::Research)
            && !spec_carries_the_behaviour
            && !matches!(self.has_durable_knowledge_since(entry.created_at_ms).await, Ok(true));
        if self.reviews_dir.as_os_str().is_empty() {
            return CloseOutcome::Blocked {
                reasons: vec!["no reviews directory is configured".to_string()],
            };
        }
        // The close-time drift pass runs on the merged specs before anything
        // is written: prose this plan just contradicted blocks the close.
        match self.drift_gate(id).await {
            Ok(reasons) if reasons.is_empty() => {}
            Ok(reasons) => return CloseOutcome::Blocked { reasons },
            Err(reason) => {
                return CloseOutcome::Blocked {
                    reasons: vec![reason],
                }
            }
        }
        // (a) Under the lock: apply the spec changes and write the files.
        let spec_close = {
            let _guard = self.guard();
            match self.write_spec_files(id) {
                Ok(Ok(close)) => close,
                Ok(Err(existing)) => {
                    return CloseOutcome::Closed {
                        report_path: existing,
                        retired_notes: 0,
                        knowledge_nudge: false,
                        spec_changes: Vec::new(),
                        spec_commit: None,
                    }
                }
                Err(reason) => {
                    return CloseOutcome::Blocked {
                        reasons: vec![reason],
                    }
                }
            }
        };
        // (b) Outside the lock: commit exactly those files, so a merge that
        // cannot be committed blocks the close instead of being forgotten.
        let spec_commit = match self.commit_spec_close(id, &spec_close).await {
            Ok(sha) => sha,
            Err(reason) => {
                return CloseOutcome::Blocked {
                    reasons: vec![reason],
                }
            }
        };
        // (c) Under the lock: write the report and mark the plan closed.
        let report_path = {
            let _guard = self.guard();
            match self.write_closed(id, &report) {
                Ok(Ok(path)) => path,
                Ok(Err(existing)) => {
                    return CloseOutcome::Closed {
                        report_path: existing,
                        retired_notes: 0,
                        knowledge_nudge: false,
                        spec_changes: Vec::new(),
                        spec_commit: None,
                    }
                }
                Err(reason) => {
                    return CloseOutcome::Blocked {
                        reasons: vec![reason],
                    }
                }
            }
        };
        let retired_notes = self.settle_notes(id, &report_path).await;
        self.capture(id, &plan).await;
        CloseOutcome::Closed {
            report_path,
            retired_notes,
            knowledge_nudge,
            spec_changes: spec_close.changes,
            spec_commit,
        }
    }

    /// Retire the plan's plan-scoped memory notes and append them to the
    /// closing report, so the lead can re-store their durable parts. Returns
    /// how many were retired; failures are logged, never block the close.
    async fn settle_notes(&self, id: &str, report_path: &str) -> usize {
        let Some(store) = &self.memory else {
            return 0;
        };
        let notes = match crate::memory::plan_scope::settle_plan_memories(store.as_ref(), id).await
        {
            Ok(notes) => notes,
            Err(e) => {
                eprintln!("plan board: settling plan notes for {id} failed: {e}");
                return 0;
            }
        };
        if notes.is_empty() {
            return 0;
        }
        let section = crate::memory::plan_scope::render_settled_notes(&notes);
        let appended = std::fs::read_to_string(report_path).and_then(|report| {
            std::fs::write(
                report_path,
                format!(
                    "{}

{section}",
                    report.trim_end()
                ),
            )
        });
        if let Err(e) = appended {
            eprintln!("plan board: could not append plan notes to {report_path}: {e}");
        }
        notes.len()
    }

    /// Close an open plan without review, recording `reason`.
    pub fn abandon(&self, id: &str, reason: &str) -> Result<BoardPlan, String> {
        let _guard = self.guard();
        let mut board = self.load_board()?;
        let mut plan = self.load_plan(id)?;
        let Some(entry) = board.plans.iter_mut().find(|e| e.id == id) else {
            return Err(unknown(id));
        };
        require_open(entry)?;
        entry.status = BoardStatus::Abandoned;
        entry.closed_at_ms = Some(now_ms());
        entry.abandon_reason = Some(collapse_whitespace(reason));
        push_line(
            &mut plan.progress,
            format!("- {} abandoned: {}", today(), collapse_whitespace(reason)),
        );
        self.save_plan(id, &plan, entry)?;
        let view = board_plan(entry, &plan);
        self.save_board(&board)?;
        Ok(view)
    }

    /// The lead's volatile-tail section: one short line per open plan.
    pub fn tail_summary(&self) -> String {
        const SHOWN: usize = 8;
        let open: Vec<BoardPlan> = self
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.status == BoardStatus::Open)
            .collect();
        let mut out = String::from("# PLAN BOARD\n");
        if open.is_empty() {
            out.push_str("No open plans.\n");
            return out;
        }
        for plan in open.iter().take(SHOWN) {
            let todo: Vec<String> = plan
                .steps
                .iter()
                .filter(|s| !s.done)
                .map(|s| s.number.to_string())
                .collect();
            let done = plan.steps.len() - todo.len();
            out.push_str(&format!(
                "- {} \"{}\" {done}/{} done; todo {}\n",
                plan.id,
                clip(&plan.title, 60),
                plan.steps.len(),
                if todo.is_empty() {
                    "none (closing)".to_string()
                } else {
                    todo.join(",")
                }
            ));
        }
        if open.len() > SHOWN {
            out.push_str(&format!(
                "- ... and {} more (plan_list)\n",
                open.len() - SHOWN
            ));
        }
        out
    }

    // ── internals ──────────────────────────────────────────────────────

    /// Whether a live, non-plan-scoped learning was written or changed at or
    /// after `since_ms`. Knowledge-backed rows use their file's modification
    /// time, which also covers amendments of records created before the plan.
    async fn has_durable_knowledge_since(&self, since_ms: u64) -> Result<bool, String> {
        let Some(store) = self.memory.as_ref() else {
            // Without a memory store there is nothing the lead can write to;
            // the opt-in gate is not applicable.
            return Ok(true);
        };
        let records = store
            .list_filtered(&MemoryFilter::new())
            .await
            .map_err(|err| err.to_string())?;
        Ok(records
            .iter()
            .any(|memory| self.is_durable_knowledge_since(memory, since_ms)))
    }

    fn is_durable_knowledge_since(&self, memory: &Memory, since_ms: u64) -> bool {
        if !matches!(
            MemoryRecordType::from_title(&memory.title),
            MemoryRecordType::Spec
                | MemoryRecordType::Decision
                | MemoryRecordType::How
                | MemoryRecordType::Bug
        ) || memory
            .data
            .get("plan_scoped")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
            || plan_scope::scoped_tier(memory.tier, &memory.title, &memory.content).is_scoped()
            || mentions_commit_hash(&memory.title)
            || mentions_commit_hash(&memory.content)
        {
            return false;
        }
        if let Some(modified_ms) = self.knowledge_modified_ms(memory) {
            return modified_ms >= since_ms;
        }
        // Authored DB rows have second precision. Comparing with the plan's
        // containing second lets a write immediately after plan_create count.
        memory.created_at >= (since_ms / 1000) as i64
    }

    fn knowledge_modified_ms(&self, memory: &Memory) -> Option<u64> {
        let relative = memory.data.get("rel_path")?.as_str()?;
        let modified = std::fs::metadata(self.knowledge.as_ref()?.dir().join(relative))
            .ok()?
            .modified()
            .ok()?;
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis()
            .try_into()
            .ok()
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn load_board(&self) -> Result<BoardFile, String> {
        match std::fs::read_to_string(self.plans_dir.join(BOARD_FILE)) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| format!("{BOARD_FILE} is not valid JSON: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BoardFile::default()),
            Err(e) => Err(format!("could not read {BOARD_FILE}: {e}")),
        }
    }

    fn save_board(&self, board: &BoardFile) -> Result<(), String> {
        let text = serde_json::to_string_pretty(board).map_err(|e| e.to_string())?;
        let tmp = self.plans_dir.join(format!("{BOARD_FILE}.tmp"));
        let path = self.plans_dir.join(BOARD_FILE);
        crate::durable::write_synced(&tmp, text.as_bytes())
            .and_then(|_| std::fs::rename(&tmp, &path))
            .map_err(|e| format!("could not write {BOARD_FILE}: {e}"))?;
        crate::durable::sync_parent_dir(&path);
        Ok(())
    }

    fn load_plan(&self, id: &str) -> Result<PlanFile, String> {
        PlanFile::read_from_file(&self.plans_dir.join(format!("{id}.md")))
            .map_err(|e| format!("could not read plan {id}: {e}"))
    }

    fn save_plan(&self, id: &str, plan: &PlanFile, entry: &BoardEntry) -> Result<(), String> {
        plan.write_to_dir_with_sections(
            &self.plans_dir,
            id,
            &entry.spec_deltas,
            &entry.spec_edits,
            &entry.sections,
        )
        .map(|_| ())
        .map_err(|e| format!("could not write plan {id}: {e}"))
    }

    /// The project root the board's `.coding/` side-car lives under.
    ///
    /// The host builds the board with `<root>/.coding/plans`; tests use
    /// `<dir>/plans`. Either way the root is the directory that holds
    /// `.coding` (or, when there is no `.coding`, the directory holding
    /// `plans`), which is where the held plan drafts hang off.
    pub fn project_root(&self) -> &Path {
        let parent = self.plans_dir.parent().unwrap_or(&self.plans_dir);
        if parent.ends_with(".coding") {
            parent.parent().unwrap_or(parent)
        } else {
            parent
        }
    }

    fn openspec_dir(&self) -> PathBuf {
        self.plans_dir
            .parent()
            .unwrap_or(&self.plans_dir)
            .join("openspec")
    }

    fn specs_dir(&self) -> PathBuf {
        self.openspec_dir().join("specs")
    }

    fn worker_context(&self, entry: &BoardEntry) -> Result<String, String> {
        let resolved = Schema::resolve(&self.openspec_dir(), Some(&entry.schema))?;
        let mut out = String::new();
        let context = resolved.config.context.trim();
        if !context.is_empty() {
            out.push_str(&format!("\n{context}\n"));
        }
        for artifact in &resolved.schema.artifacts {
            let instruction = artifact.instruction.trim();
            if !instruction.is_empty() {
                out.push_str(&format!(
                    "\n### Artifact: {}\n{instruction}\n",
                    artifact.id
                ));
            }
        }
        if out.is_empty() {
            Ok(out)
        } else {
            Ok(format!("\n## Project context\n{out}"))
        }
    }

    fn validate_artifacts(
        &self,
        resolved: &ResolvedSchema,
        plan: &PlanFile,
        deltas: &[Delta],
        sections: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        for (id, text) in sections {
            let Some(artifact) = resolved.schema.artifact(id) else {
                return Err(format!(
                    "OpenSpec schema '{}' has no artifact '{id}'; valid artifact ids: {}",
                    resolved.schema.name,
                    resolved
                        .schema
                        .artifacts
                        .iter()
                        .map(|artifact| artifact.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            };
            if let Some(source) = mapped_artifact_source(id) {
                return Err(format!(
                    "artifact '{id}' is supplied by {source}, not the sections object"
                ));
            }
            if text.trim() == artifact.template_text.trim() {
                return Err(self.artifact_guidance(
                    resolved,
                    id,
                    "is still identical to its template; replace the template with the plan's findings",
                ));
            }
        }
        // The built-in schema is a description of the existing board fields,
        // not a new gate: spec deltas and a design remain encouraged, optional.
        if resolved.schema.name == "spec-driven" {
            return Ok(());
        }
        let roots = resolved
            .schema
            .artifacts
            .iter()
            .filter(|artifact| self.artifact_present(&resolved.schema, artifact.id.as_str(), plan, deltas, sections))
            .map(|artifact| artifact.id.clone())
            .collect::<Vec<_>>();
        let blockers = self.artifact_blockers(resolved, plan, deltas, sections, &roots);
        if blockers.is_empty() {
            Ok(())
        } else {
            Err(blockers.join("\n\n"))
        }
    }

    fn artifact_blockers(
        &self,
        resolved: &ResolvedSchema,
        plan: &PlanFile,
        deltas: &[Delta],
        sections: &BTreeMap<String, String>,
        roots: &[String],
    ) -> Vec<String> {
        let mut blockers = Vec::new();
        for id in roots {
            self.collect_artifact_blockers(
                resolved,
                plan,
                deltas,
                sections,
                id,
                &mut blockers,
            );
        }
        blockers.sort();
        blockers.dedup();
        blockers
    }

    fn collect_artifact_blockers(
        &self,
        resolved: &ResolvedSchema,
        plan: &PlanFile,
        deltas: &[Delta],
        sections: &BTreeMap<String, String>,
        id: &str,
        blockers: &mut Vec<String>,
    ) {
        if !self.artifact_present(&resolved.schema, id, plan, deltas, sections) {
            blockers.push(self.artifact_guidance(
                resolved,
                id,
                "is required but missing (or still template text)",
            ));
            return;
        }
        // Schema loading has already rejected cycles. The built-in schema's
        // optional design/specs chain intentionally does not gate dispatch.
        if resolved.schema.name == "spec-driven" {
            return;
        }
        if let Some(artifact) = resolved.schema.artifact(id) {
            for required in &artifact.requires {
                self.collect_artifact_blockers(
                    resolved, plan, deltas, sections, required, blockers,
                );
            }
        }
    }

    fn artifact_present(
        &self,
        schema: &Schema,
        id: &str,
        plan: &PlanFile,
        deltas: &[Delta],
        sections: &BTreeMap<String, String>,
    ) -> bool {
        match id {
            "proposal" => !plan.goal.trim().is_empty(),
            "design" => {
                plan.decisions.as_deref().is_some_and(|text| !text.trim().is_empty())
                    || plan
                        .interfaces
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
            }
            "tasks" => !plan.steps.is_empty(),
            "specs" => !deltas.is_empty(),
            _ => sections.get(id).is_some_and(|text| {
                !text.trim().is_empty()
                    && schema.artifact(id).is_some_and(|artifact| {
                        text.trim() != artifact.template_text.trim()
                    })
            }),
        }
    }

    fn artifact_guidance(&self, resolved: &ResolvedSchema, id: &str, problem: &str) -> String {
        let Some(artifact) = resolved.schema.artifact(id) else {
            return format!(
                "OpenSpec schema '{}' requires unknown artifact '{id}'",
                resolved.schema.name
            );
        };
        let source = mapped_artifact_source(id)
            .map(str::to_string)
            .unwrap_or_else(|| format!("plan_create/plan_update sections.{id}"));
        let mut out = format!(
            "OpenSpec schema '{}': artifact '{id}' {problem}. Supply {source}.\nTemplate (templates/{}):\n{}\nInstruction:\n{}",
            resolved.schema.name,
            artifact.template,
            artifact.template_text.trim(),
            artifact.instruction.trim()
        );
        if let Some(rules) = resolved.config.rules.get(id) {
            out.push_str("\nConfig rules:");
            for rule in rules {
                out.push_str(&format!("\n- {rule}"));
            }
        }
        out
    }

    /// Validate the prose edits a plan carries against the specs as they stand
    /// before the plan applies.
    ///
    /// A capability must exist or be created by one of the plan's own deltas;
    /// the section must not be one requirement changes maintain; section
    /// titles are matched case-sensitively, so a case-only mismatch is refused
    /// naming the title the spec actually uses.
    fn validate_spec_edits(&self, edits: &[SpecEdit], deltas: &[Delta]) -> Result<(), String> {
        if edits.is_empty() {
            return Ok(());
        }
        let created: BTreeSet<String> = deltas
            .iter()
            .map(|delta| delta.capability.trim().to_lowercase())
            .collect();
        const RESERVED: [&str; 3] = ["Requirements", "History", "Removed Requirements"];
        for edit in edits {
            let capability = edit.capability.trim();
            archive::validate_capability(capability)?;
            let section = edit.section.trim();
            if section.is_empty() {
                return Err(format!(
                    "the spec edit of capability '{capability}' needs a section title"
                ));
            }
            if let Some(reserved) = RESERVED
                .iter()
                .find(|name| section.eq_ignore_ascii_case(name))
            {
                return Err(format!(
                    "the spec edit of capability '{capability}' names section '{section}'; \
                     '{reserved}' is maintained by requirement changes, not by a section edit"
                ));
            }
            if edit.text.trim().is_empty() {
                return Err(format!(
                    "the spec edit of capability '{capability}' section '{section}' needs the \
                     section's new text"
                ));
            }
            let change = collapse_whitespace(&edit.change);
            if change.is_empty() {
                return Err(format!(
                    "the spec edit of capability '{capability}' section '{section}' needs a \
                     one-line change note"
                ));
            }
            if change.chars().count() > 160 {
                return Err(format!(
                    "the spec edit of capability '{capability}' section '{section}' has a change \
                     note longer than 160 characters"
                ));
            }
            let current = archive::load_current_spec(&self.specs_dir(), capability)?;
            if current.is_none() && !created.contains(&capability.to_lowercase()) {
                return Err(format!(
                    "the spec edit names capability '{capability}' section '{section}', but \
                     .coding/openspec/specs/{capability}/spec.md does not exist and the plan \
                     adds no requirement that creates it"
                ));
            }
            if let Some(existing) = current
                .as_ref()
                .and_then(|spec| case_mismatched_section(spec, section))
            {
                return Err(format!(
                    "the spec edit of capability '{capability}' names section '{section}'; the \
                     spec's section is '{existing}' (section titles are case-sensitive)"
                ));
            }
        }
        Ok(())
    }

    /// Move an `added` entry this plan already added or modified into the
    /// delta's `modified` list.
    ///
    /// A plan_update that revises a requirement the same plan wrote sends it
    /// under `added` as often as under `modified`. As `added` the second entry
    /// collides with the plan's own delta — `apply` refuses it as "already
    /// exists" — which is not a conflict with the merged spec at all. Moving
    /// it to `modified` applies it exactly as a revision sent under
    /// `modified`: [`revision_gate`](Self::revision_gate) still demands
    /// `revised_because`, and close still folds the versions with the first
    /// operation winning. A requirement this plan never touched keeps its
    /// `added` entry, so a name the merged spec already has is still refused.
    fn fold_plan_revisions(&self, stored: &[Delta], new: &mut [Delta]) {
        let mut changed: BTreeSet<(String, String)> = BTreeSet::new();
        for delta in stored {
            let capability = delta.capability.trim().to_lowercase();
            for requirement in delta.added.iter().chain(&delta.modified) {
                changed.insert((capability.clone(), requirement.name.clone()));
            }
        }
        for delta in new.iter_mut() {
            let capability = delta.capability.trim().to_lowercase();
            let mut added = Vec::with_capacity(delta.added.len());
            for requirement in std::mem::take(&mut delta.added) {
                if changed.contains(&(capability.clone(), requirement.name.clone())) {
                    delta.modified.push(requirement);
                } else {
                    added.push(requirement);
                }
            }
            delta.added = added;
        }
    }

    /// Refuse a revision of a requirement this plan already changed unless the
    /// new version says why the earlier one was rejected.
    fn revision_gate(&self, stored: &[Delta], new: &[Delta]) -> Result<(), String> {
        let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
        for delta in stored {
            let capability = delta.capability.trim().to_lowercase();
            for requirement in delta.added.iter().chain(&delta.modified) {
                seen.insert((capability.clone(), requirement.name.clone()));
            }
        }
        for delta in new {
            let capability = delta.capability.trim().to_lowercase();
            for requirement in delta.added.iter().chain(&delta.modified) {
                if !seen.contains(&(capability.clone(), requirement.name.clone())) {
                    continue;
                }
                if requirement.revised_because.trim().chars().count() >= 10 {
                    continue;
                }
                return Err(format!(
                    "requirement '{}' of '{}' was already changed by this plan; pass \
                     revised_because saying why the earlier version was rejected (at least 10 \
                     characters)",
                    requirement.name, delta.capability
                ));
            }
        }
        Ok(())
    }

    fn validate_spec_deltas(&self, deltas: &[Delta]) -> Result<(), String> {
        let specs_dir = self.specs_dir();
        let mut current: BTreeMap<String, Option<Spec>> = BTreeMap::new();
        for delta in deltas {
            if !current.contains_key(&delta.capability) {
                current.insert(
                    delta.capability.clone(),
                    load_current_spec(&specs_dir, &delta.capability)?,
                );
            }
            let base = current
                .get(&delta.capability)
                .expect("the capability spec was just loaded");
            let next = apply(base.as_ref(), delta).map_err(|error| error.to_string())?;
            current.insert(delta.capability.clone(), Some(next));
        }
        Ok(())
    }

    /// The capabilities that govern each of `paths`, in input order — the
    /// read-only lookup a lead runs before writing a plan.
    ///
    /// The `plan_create` spec-impact gate refuses a plan whose steps touch a
    /// capability's governed file without a spec delta for that capability,
    /// and the map lives in per-project config a lead cannot see, so a lead
    /// asks first instead of paying a refusal and a whole-plan resend. Both
    /// this lookup and the gate run [`governed_capabilities`], so the two can
    /// never disagree about who governs a file.
    pub fn spec_owners(&self, paths: &[String]) -> Result<Vec<(String, Vec<String>)>, String> {
        let config = OpenSpecConfig::load(&self.openspec_dir())?;
        let hits = governed_capabilities(&config, paths);
        Ok(paths
            .iter()
            .map(|path| {
                let capabilities = hits
                    .iter()
                    .filter(|(_, touched)| touched.contains(path))
                    .map(|(capability, _)| capability.clone())
                    .collect();
                (path.clone(), capabilities)
            })
            .collect())
    }

    /// The spec-impact gate (2026-11-05): OpenSpec is enforced, not
    /// encouraged. A plan whose steps touch a capability's governed files
    /// (config.yaml `governed_files`) must carry a spec delta for that
    /// capability or an explicit no-spec-impact declaration with a reason,
    /// and a delta that creates a new capability must find its governed
    /// files declared in the map. `deltas` is every delta the plan will
    /// carry (a hit capability is covered by any of them); `new_deltas`
    /// is the subset this call adds, which the new-capability rule
    /// applies to. Returns one refusal block per ungated capability, in
    /// map order.
    fn spec_impact_issues(
        &self,
        steps: &[String],
        deltas: &[Delta],
        new_deltas: &[Delta],
        declared_none: bool,
    ) -> Result<Vec<String>, String> {
        let config = OpenSpecConfig::load(&self.openspec_dir())?;
        let mut issues = Vec::new();
        if !declared_none {
            let paths: Vec<String> = steps.iter().flat_map(|text| step_paths(text)).collect();
            // One matcher for the gate and for the read-only `spec_owners`
            // lookup, so a plan refused here names exactly the capabilities a
            // lookup before writing named.
            for (capability, touched) in governed_capabilities(&config, &paths) {
                if deltas.iter().any(|delta| delta.capability == capability) {
                    continue;
                }
                issues.push(format!(
                    "the steps touch {} — governed by the '{capability}' capability, \
                     but this plan carries no spec delta for it. Either attach one \
                     (plan_create or plan_update spec_deltas with capability \
                     '{capability}'), or declare no spec impact explicitly with a \
                     reason (plan_create spec_impact: {{\"none\": true, \"reason\": \
                     \"...\"}})",
                    touched
                        .iter()
                        .map(|file| format!("'{file}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        let mut seen = BTreeSet::new();
        for delta in new_deltas {
            if !seen.insert(delta.capability.clone())
                || load_current_spec(&self.specs_dir(), &delta.capability)?.is_some()
            {
                continue;
            }
            if config
                .governed_files
                .get(&delta.capability)
                .is_none_or(|files| files.is_empty())
            {
                issues.push(format!(
                    "the spec delta creates the new capability '{}', which declares \
                     no governed files. Add its 'governed_files' entry to \
                     .coding/openspec/config.yaml naming the files whose changes \
                     affect it, then retry",
                    delta.capability
                ));
            }
        }
        Ok(issues)
    }

    fn load(&self, id: &str) -> Result<(BoardEntry, PlanFile), String> {
        let entry = self
            .load_board()?
            .plans
            .into_iter()
            .find(|e| e.id == id)
            .ok_or_else(|| unknown(id))?;
        let plan = self.load_plan(id)?;
        Ok((entry, plan))
    }

    /// An 8-hex id no plan file or board row uses.
    fn fresh_id(&self, board: &BoardFile) -> String {
        loop {
            let id: String = uuid::Uuid::new_v4()
                .simple()
                .to_string()
                .chars()
                .take(8)
                .collect();
            if !board.plans.iter().any(|e| e.id == id)
                && !self.plans_dir.join(format!("{id}.md")).exists()
            {
                return id;
            }
        }
    }

    /// The plan's spec changes as the close applies them.
    ///
    /// Exactly one place builds this, so a field added to
    /// [`archive::SpecChanges`] (the declared spec edits) is set in one place.
    fn spec_changes_of(entry: &BoardEntry) -> archive::SpecChanges<'_> {
        archive::SpecChanges {
            deltas: &entry.spec_deltas,
            edits: &entry.spec_edits,
            declared: &entry.declared_spec_edits,
        }
    }

    /// Under the lock: apply the plan's spec changes and write every file.
    ///
    /// The inner `Err` carries the report of a plan another call already
    /// closed. Nothing is committed here: the caller commits outside the lock,
    /// so a slow git process never blocks another tool call.
    fn write_spec_files(&self, id: &str) -> Result<Result<SpecClose, String>, String> {
        let board = self.load_board()?;
        let Some(entry) = board.plans.iter().find(|e| e.id == id) else {
            return Err(unknown(id));
        };
        match entry.status {
            BoardStatus::Open => {}
            BoardStatus::Closed => {
                return Ok(Err(entry.report_path.clone().unwrap_or_default()));
            }
            BoardStatus::Abandoned => return Err(format!("plan {id} was abandoned")),
        }
        let plan = self.load_plan(id)?;
        let mut close = SpecClose {
            title: plan.title.clone(),
            changes: spec_change_lines(entry, id),
            ..SpecClose::default()
        };
        if entry.spec_deltas.is_empty()
            && entry.spec_edits.is_empty()
            && entry.declared_spec_edits.is_empty()
        {
            return Ok(Ok(close));
        }
        let openspec_dir = self.openspec_dir();
        // Idempotent OpenSpec close: the archive marker is written last, so its
        // presence means an earlier attempt already applied every delta and
        // wrote the archive — only the commit, report and board save remain.
        if archive::already_archived(&openspec_dir, id) {
            close.already_archived = true;
            return Ok(Ok(close));
        }
        let resolved = Schema::resolve(&openspec_dir, Some(&entry.schema))?;
        let prepared = archive::prepare_close(
            &openspec_dir,
            id,
            &plan,
            &resolved,
            Self::spec_changes_of(entry),
            &entry.sections,
            &today(),
        )?;
        // The merged texts carry the change lines of exactly what was applied,
        // so the close notice names what this close did rather than what the
        // board thinks it asked for.
        let merged = prepared.merged.clone();
        close.written = prepared.write()?;
        close.changes = merged
            .iter()
            .flat_map(|(capability, _, _, lines)| {
                lines
                    .iter()
                    .map(move |line| format!("{}: {line}", capability.trim()))
            })
            .collect();
        Ok(Ok(close))
    }

    /// Commit the spec merge one close wrote, outside the board lock.
    ///
    /// Without a committer, or with nothing to commit, this is a no-op. A git
    /// failure is returned so the close can block instead of reporting success
    /// over an uncommitted merge.
    async fn commit_spec_close(&self, id: &str, close: &SpecClose) -> Result<Option<String>, String> {
        let Some(committer) = &self.committer else {
            return Ok(None);
        };
        let Some(repo_root) = self.repo_root() else {
            return Err(format!(
                "could not commit the spec merge of plan {id}: the repository root could not be \
                 derived from '{}'. Run git from the project root or tick the last step again.",
                self.plans_dir.display()
            ));
        };
        let message = format!("spec: close plan {id} {}", close.title);
        if !close.written.is_empty() {
            let paths = repo_paths(&repo_root, &close.written)?;
            return committer
                .commit(&repo_root, &paths, &message)
                .await
                .map(Some)
                .map_err(|error| {
                    format!(
                        "could not commit the spec merge of plan {id}: {error}. Files written: \
                         {}. Commit them or fix git, then tick the last step again.",
                        paths.join(", ")
                    )
                });
        }
        if !close.already_archived {
            return Ok(None);
        }
        let openspec_dir = self.openspec_dir();
        let Some(prefix) = repo_path(&repo_root, &openspec_dir) else {
            return Ok(None);
        };
        let pending = committer
            .uncommitted(&repo_root, &prefix)
            .await
            .map_err(|error| {
                format!(
                    "could not read the spec merge state of plan {id}: {error}. Fix git, then \
                     tick the last step again."
                )
            })?;
        if pending.is_empty() {
            return Ok(None);
        }
        committer
            .commit(&repo_root, &pending, &message)
            .await
            .map(Some)
            .map_err(|error| {
                format!(
                    "could not commit the spec merge of plan {id}: {error}. Files written: {}. \
                     Commit them or fix git, then tick the last step again.",
                    pending.join(", ")
                )
            })
    }

    /// The uncommitted files under `.coding/openspec`, repo-relative.
    ///
    /// Cheap — one `git status` — so `plan_list` can warn about a spec merge
    /// left in the checkout (decision D10). Empty without a committer, outside
    /// a repository, or when git cannot be read: a warning line never fails a
    /// listing.
    pub async fn uncommitted_spec_files(&self) -> Vec<String> {
        let Some(committer) = &self.committer else {
            return Vec::new();
        };
        let Some(repo_root) = self.repo_root() else {
            return Vec::new();
        };
        let Some(prefix) = repo_path(&repo_root, &self.openspec_dir()) else {
            return Vec::new();
        };
        committer
            .uncommitted(&repo_root, &prefix)
            .await
            .unwrap_or_default()
    }

    /// The project's OpenSpec hygiene (decision D10): ownership debt, spec
    /// files left uncommitted, open drift findings and closed plans that owe a
    /// backfill.
    ///
    /// Best effort per section: a broken ownership map reports no ownership
    /// debt rather than failing the whole report, so the lead still sees what
    /// can be measured.
    ///
    /// Backfill debt is cut off per capability at the moment its `spec.md` was
    /// first committed (decision D11): a plan that closed before the capability
    /// had any spec owed nothing then. An unknown first commit — no committer,
    /// a file git never recorded, a git error — counts the plan instead, so a
    /// real debt is never hidden.
    pub async fn hygiene(&self) -> Result<HygieneReport, String> {
        let openspec_dir = self.openspec_dir();
        let config = OpenSpecConfig::load(&openspec_dir)?;
        let specs_dir = openspec_dir.join("specs");
        let capabilities: Vec<String> = Capability::load_all(&specs_dir)
            .unwrap_or_default()
            .into_iter()
            .map(|capability| capability.name)
            .collect();
        let ownership = match self.repo_root() {
            Some(repo_root) => ownership::lint(&repo_root, &config, &capabilities)
                .unwrap_or_else(|_| ownership::OwnershipReport::default()),
            None => ownership::OwnershipReport::default(),
        };
        let uncommitted_spec_files = self.uncommitted_spec_files().await;
        let mut open_drift = Vec::new();
        let mut needs_backfill = Vec::new();
        // At most one `git log` per capability: when its `spec.md` was first
        // committed is the cutoff of the backfill debt it can owe.
        let mut first_commits: BTreeMap<String, Option<u64>> = BTreeMap::new();
        for entry in &self.load_board()?.plans {
            if entry.status == BoardStatus::Open {
                for finding in &entry.spec_findings {
                    if finding.status == FindingStatus::Open {
                        open_drift.push((
                            entry.id.clone(),
                            finding.id.clone(),
                            finding.excerpt.clone(),
                        ));
                    }
                }
            }
            if entry.status != BoardStatus::Closed {
                continue;
            }
            // A closed plan whose file is gone owes nothing we can measure.
            let Ok(plan) = self.load_plan(&entry.id) else {
                continue;
            };
            let paths: Vec<String> = plan
                .steps
                .iter()
                .flat_map(|step| step_paths(&step.text))
                .collect();
            let mut owned: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for path in &paths {
                for capability in ownership::owners(&config, path) {
                    owned.entry(capability).or_default().push(path.clone());
                }
            }
            for (capability, files) in owned {
                let spec_path = specs_dir.join(&capability).join("spec.md");
                let Ok(text) = std::fs::read_to_string(&spec_path) else {
                    continue;
                };
                // History — spec-level or requirement-level — is the record
                // this plan's change is owed; the backfills list is the second
                // guard for a change that was recorded after the fact.
                if text.contains(&format!("plan {}", entry.id)) {
                    continue;
                }
                if entry.backfills.iter().any(|backfill| {
                    backfill.deltas.iter().any(|delta| delta.capability == capability)
                        || backfill.edits.iter().any(|edit| edit.capability == capability)
                }) {
                    continue;
                }
                let cutoff = self
                    .spec_first_commit_ms(&mut first_commits, &capability, &spec_path)
                    .await;
                let closed_before_spec = match (entry.closed_at_ms, cutoff) {
                    (Some(closed), Some(first)) => closed < first,
                    _ => false,
                };
                if closed_before_spec {
                    continue;
                }
                let title = if entry.no_spec_impact.is_some() {
                    format!("{} (declared no spec impact)", plan.title)
                } else {
                    plan.title.clone()
                };
                let mut files = files;
                files.sort_by_key(|path| path.to_lowercase());
                files.dedup();
                needs_backfill.push((entry.id.clone(), title, capability, files));
            }
        }
        Ok(HygieneReport {
            ownership,
            uncommitted_spec_files,
            open_drift,
            needs_backfill,
        })
    }

    /// When `capability`'s `spec.md` was first committed, in Unix milliseconds,
    /// cached in `cache` for this report (decision D11).
    ///
    /// `None` means the cutoff is unknown — no committer, a path outside the
    /// repository, or a git error — and an unknown cutoff counts every plan
    /// rather than hiding one. The cache holds one `git log` per capability.
    async fn spec_first_commit_ms(
        &self,
        cache: &mut BTreeMap<String, Option<u64>>,
        capability: &str,
        spec_path: &Path,
    ) -> Option<u64> {
        if let Some(known) = cache.get(capability) {
            return *known;
        }
        let known = match (&self.committer, self.repo_root()) {
            (Some(committer), Some(repo_root)) => match repo_path(&repo_root, spec_path) {
                Some(path) => committer
                    .first_commit_ms(&repo_root, &path)
                    .await
                    .unwrap_or_default(),
                None => None,
            },
            _ => None,
        };
        cache.insert(capability.to_string(), known);
        known
    }

    /// Record a closed plan's spec change after the fact (decision D9).
    ///
    /// The plan must be closed: an open plan carries its spec changes itself,
    /// and reopening one to add them would lose its close record. The deltas
    /// and edits apply to the current specs exactly as a close applies them, in
    /// an archive folder marked `-backfill`, and the result is one
    /// `spec: backfill plan …` commit plus a record on the board row.
    pub async fn backfill_spec(
        &self,
        plan_id: &str,
        deltas: Vec<Delta>,
        edits: Vec<SpecEdit>,
        ledger: &dyn TeamLedger,
    ) -> Result<BackfillOutcome, String> {
        if deltas.is_empty() && edits.is_empty() {
            return Err(format!(
                "a backfill of plan {plan_id} needs at least one spec delta or spec edit"
            ));
        }
        // A backfill applies to the live specs exactly like a plan's own spec
        // change, so it passes the same validation: a delta must apply to the
        // current spec, and an edit may not rewrite a reserved section.
        self.validate_spec_deltas(&deltas)?;
        self.validate_spec_edits(&edits, &deltas)?;
        let openspec_dir = self.openspec_dir();
        let date = today();
        let merge_commits = ledger.merge_commits(plan_id).await;
        let (title, recorded_date, written) = {
            let _guard = self.guard();
            let board = self.load_board()?;
            let entry = board
                .plans
                .iter()
                .find(|entry| entry.id == plan_id)
                .ok_or_else(|| unknown(plan_id))?;
            match entry.status {
                BoardStatus::Closed => {}
                BoardStatus::Open => {
                    return Err(format!(
                        "plan {plan_id} is open; put spec changes on it with plan_update"
                    ));
                }
                BoardStatus::Abandoned => {
                    return Err(format!(
                        "plan {plan_id} was abandoned; only a closed plan can be backfilled"
                    ));
                }
            }
            let plan = self.load_plan(plan_id)?;
            // An identical record means this backfill already ran: a retry
            // after a failed commit only has to commit what is left over.
            let already = entry
                .backfills
                .iter()
                .find(|backfill| backfill.deltas == deltas && backfill.edits == edits);
            if let Some(backfill) = already {
                (plan.title.clone(), backfill.date.clone(), Vec::new())
            } else {
                let resolved = Schema::resolve(&openspec_dir, Some(&entry.schema)).map_err(
                    |error| format!("cannot backfill plan {plan_id}: {error}"),
                )?;
                let prepared = archive::prepare_backfill(
                    &openspec_dir,
                    plan_id,
                    &plan,
                    &resolved,
                    archive::SpecChanges {
                        deltas: &deltas,
                        edits: &edits,
                        declared: &[],
                    },
                    &merge_commits,
                    &date,
                )
                .map_err(|error| format!("cannot backfill plan {plan_id}: {error}"))?;
                let written = prepared.write()?;
                // Recorded before the commit, so a retry after a failed commit
                // finds the record and only commits what is left over.
                let mut board = self.load_board()?;
                if let Some(entry) = board.plans.iter_mut().find(|entry| entry.id == plan_id) {
                    entry.backfills.push(BackfillRecord {
                        date: date.clone(),
                        deltas: deltas.clone(),
                        edits: edits.clone(),
                    });
                }
                self.save_board(&board)?;
                (plan.title.clone(), date.clone(), written)
            }
        };
        let spec_commit = self
            .commit_backfill(plan_id, &title, &written)
            .await?;
        let folder = archive::backfill_folder_name(plan_id, &title, &recorded_date);
        let archive_path = openspec_dir.join("changes").join("archive").join(folder);
        let archive_dir = match self.repo_root() {
            Some(repo_root) => repo_path(&repo_root, &archive_path)
                .unwrap_or_else(|| archive_path.to_string_lossy().into_owned()),
            None => archive_path.to_string_lossy().into_owned(),
        };
        Ok(BackfillOutcome {
            spec_changes: backfill_change_lines(&deltas, &edits),
            spec_commit,
            archive_dir,
        })
    }

    /// Commit the spec files one backfill wrote, outside the board lock.
    ///
    /// Without a committer, or with nothing uncommitted, this is a no-op. A git
    /// failure is returned, naming the written files, so the lead can commit
    /// them rather than believe the backfill landed.
    async fn commit_backfill(
        &self,
        plan_id: &str,
        title: &str,
        written: &[PathBuf],
    ) -> Result<Option<String>, String> {
        let Some(committer) = &self.committer else {
            return Ok(None);
        };
        let Some(repo_root) = self.repo_root() else {
            return Err(format!(
                "could not commit the spec backfill of plan {plan_id}: the repository root \
                 could not be derived from '{}'. Run git from the project root and retry.",
                self.plans_dir.display()
            ));
        };
        let message = format!("spec: backfill plan {plan_id} {title}");
        let paths = if written.is_empty() {
            let openspec_dir = self.openspec_dir();
            let Some(prefix) = repo_path(&repo_root, &openspec_dir) else {
                return Ok(None);
            };
            committer
                .uncommitted(&repo_root, &prefix)
                .await
                .map_err(|error| {
                    format!(
                        "could not read the spec backfill state of plan {plan_id}: {error}. \
                         Fix git and retry."
                    )
                })?
        } else {
            repo_paths(&repo_root, written)?
        };
        if paths.is_empty() {
            return Ok(None);
        }
        committer
            .commit(&repo_root, &paths, &message)
            .await
            .map(Some)
            .map_err(|error| {
                format!(
                    "could not commit the spec backfill of plan {plan_id}: {error}. Files \
                     written: {}. Commit them or fix git, then retry.",
                    paths.join(", ")
                )
            })
    }

    /// The repository root, derived from the plans dir like `capture` does.
    fn repo_root(&self) -> Option<PathBuf> {
        self.plans_dir
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .filter(|root| !root.as_os_str().is_empty())
    }

    /// Under the lock: write the report and mark the plan closed. The inner
    /// `Err` carries the report of a plan another call closed first.
    fn write_closed(&self, id: &str, report: &str) -> Result<Result<String, String>, String> {
        let mut board = self.load_board()?;
        let Some(entry) = board.plans.iter_mut().find(|e| e.id == id) else {
            return Err(unknown(id));
        };
        match entry.status {
            BoardStatus::Open => {}
            BoardStatus::Closed => {
                return Ok(Err(entry.report_path.clone().unwrap_or_default()));
            }
            BoardStatus::Abandoned => return Err(format!("plan {id} was abandoned")),
        }
        let now = now_ms();
        let name = format!("team-{id}-{}.md", report_stamp((now / 1000) as i64));
        let path = self.reviews_dir.join(name);
        std::fs::create_dir_all(&self.reviews_dir)
            .and_then(|_| std::fs::write(&path, report))
            .map_err(|e| {
                format!(
                    "could not write the review report '{}': {e}",
                    path.display()
                )
            })?;
        let report_path = path.to_string_lossy().into_owned();
        entry.status = BoardStatus::Closed;
        entry.closed_at_ms = Some(now);
        entry.report_path = Some(report_path.clone());
        self.save_board(&board)?;
        Ok(Ok(report_path))
    }

    /// The PLAN:/BUG: digests. Best effort: the plan is already closed.
    async fn capture(&self, id: &str, plan: &PlanFile) {
        let Some(store) = &self.memory else {
            return;
        };
        let repo_root = self
            .plans_dir
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .filter(|root| !root.as_os_str().is_empty());
        let result = crate::memory::finish_capture::capture_finish(
            store.as_ref(),
            plan,
            id,
            &self.plans_dir,
            repo_root,
            (now_ms() / 1000) as i64,
            self.knowledge.clone(),
        )
        .await;
        if let Err(e) = result {
            eprintln!("plan board: capture for {id} failed: {e}");
        }
    }
}

/// Load the current spec for a capability, if one has been written.
fn load_current_spec(specs_dir: &Path, capability: &str) -> Result<Option<Spec>, String> {
    let path = specs_dir.join(capability).join("spec.md");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "could not read spec for capability '{capability}' at '{}': {error}",
                path.display()
            ));
        }
    };
    Spec::parse(&text)
        .map(Some)
        .map_err(|error| format!("invalid spec for capability '{capability}': {error}"))
}

fn mapped_artifact_source(id: &str) -> Option<&'static str> {
    match id {
        "proposal" => Some("the plan's goal and context"),
        "design" => Some("the plan's decisions and interfaces"),
        "tasks" => Some("the plan's steps"),
        "specs" => Some("the plan's spec_deltas"),
        _ => None,
    }
}

/// Whether `plan` is exempt from the lead-check gate, and why.
fn lead_check_exemption(plan: &PlanFile, evidence: &CloseEvidence) -> Option<&'static str> {
    if plan.kind == PlanKind::Research {
        return Some("research plans are exempt");
    }
    if evidence.merges.is_empty() {
        return Some("the plan merged no worker change");
    }
    if evidence.docs_only {
        return Some("every merge of this plan changed Markdown files only");
    }
    if !evidence.lead_check_configured {
        return Some("no lead-check command is configured in .coding/checks.toml");
    }
    None
}

/// Whether `plan` is exempt from the closing-verification gate, and why.
fn closing_verification_exemption(
    plan: &PlanFile,
    evidence: &CloseEvidence,
    external_lead_attached: bool,
) -> Option<&'static str> {
    if plan.kind == PlanKind::Research {
        return Some("research plans are exempt");
    }
    if evidence.merges.is_empty() {
        return Some("the plan merged no worker change");
    }
    if evidence.docs_only {
        return Some("every merge of this plan changed Markdown files only");
    }
    if !external_lead_attached {
        return Some("no external lead is attached");
    }
    None
}

/// Whether two merge lists name the same commits, ignoring order and repeats.
fn same_merge_set(a: &[String], b: &[String]) -> bool {
    fn sorted(list: &[String]) -> Vec<&str> {
        let mut items: Vec<&str> = list.iter().map(String::as_str).collect();
        items.sort_unstable();
        items.dedup();
        items
    }
    sorted(a) == sorted(b)
}

/// The first `max` characters of `text`.
fn take_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn board_plan(entry: &BoardEntry, plan: &PlanFile) -> BoardPlan {
    BoardPlan {
        id: entry.id.clone(),
        title: plan.title.clone(),
        goal: plan.goal.clone(),
        kind: plan.kind.to_string(),
        status: entry.status,
        closed_at_ms: entry.closed_at_ms,
        report_path: entry.report_path.clone(),
        spec_deltas: entry.spec_deltas.clone(),
        spec_edits: entry.spec_edits.clone(),
        spec_findings: entry.spec_findings.clone(),
        context: plan.context.clone(),
        schema: entry.schema.clone(),
        sections: entry.sections.clone(),
        no_spec_impact: entry.no_spec_impact.clone(),
        lead_check: entry.lead_check.clone(),
        closing_verification: entry.closing_verification.clone(),
        steps: plan
            .steps
            .iter()
            .map(|s| BoardStep {
                number: s.index + 1,
                header: s.header.clone(),
                text: s.text.clone(),
                done: s.done,
            })
            .collect(),
    }
}

/// An existing section title that differs from `title` only by case.
///
/// Titles are matched case-sensitively, so `Purpose` and `purpose` are two
/// different sections to the parser; a plan naming the wrong case would
/// silently create a second section, so validation names the real one.
fn case_mismatched_section(spec: &Spec, title: &str) -> Option<String> {
    let title = title.trim();
    for line in spec.render().lines() {
        let Some(heading) = line.strip_prefix("## ") else {
            continue;
        };
        let heading = heading.trim_end();
        if heading != title && heading.eq_ignore_ascii_case(title) {
            return Some(heading.to_string());
        }
    }
    None
}

/// The board's spec changes in plain words: one line per delta entry and edit.
fn spec_change_lines(entry: &BoardEntry, plan_id: &str) -> Vec<String> {
    let (deltas, _) = consolidate_revisions(&entry.spec_deltas, plan_id);
    let mut lines = Vec::new();
    for delta in &deltas {
        for line in summary_lines(std::slice::from_ref(delta)) {
            lines.push(format!("{}: {line}", delta.capability.trim()));
        }
    }
    for edit in &entry.spec_edits {
        lines.push(format!(
            "{}: {} edited — {}",
            edit.capability.trim(),
            edit.section.trim(),
            collapse_whitespace(&edit.change)
        ));
    }
    lines
}

/// The plain-words lines one backfill applied, one per delta entry and edit.
fn backfill_change_lines(deltas: &[Delta], edits: &[SpecEdit]) -> Vec<String> {
    let mut lines = Vec::new();
    for delta in deltas {
        for line in summary_lines(std::slice::from_ref(delta)) {
            lines.push(format!("{}: {line}", delta.capability.trim()));
        }
    }
    for edit in edits {
        lines.push(format!(
            "{}: {} edited — {}",
            edit.capability.trim(),
            edit.section.trim(),
            collapse_whitespace(&edit.change)
        ));
    }
    lines
}

/// What the drift pass's prepare phase found to do.
enum DriftPreparation {
    /// Nothing to check: the plan is not open, carries no spec changes, or is
    /// already archived.
    Nothing,
    /// The gate's cache answered: these recorded findings still block the close.
    Recorded(Vec<String>),
    /// The specs to check, with the plan-wide hash a completed pass remembers.
    Work {
        /// The hash of the plan's spec deltas and edits.
        hash: String,
        /// One input per spec whose merged text changed since its last check.
        wanted: Vec<DriftInput>,
        /// Every current spec with its own check hash.
        current: Vec<(String, String)>,
    },
}

/// The outcome of one spec's drift check.
struct DriftCheck {
    /// The spec the check ran on.
    input: DriftInput,
    /// What it found.
    items: Vec<DriftItem>,
    /// Whether its model pass completed.
    completed: bool,
}

/// A stable hash of the plan's spec changes, so the drift pass re-runs only
/// when the deltas or edits changed since the last pass.
fn drift_hash(entry: &BoardEntry) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let payload = serde_json::to_vec(&(&entry.spec_deltas, &entry.spec_edits)).unwrap_or_default();
    hasher.update(payload);
    hex_digest(&hasher.finalize())
}

/// A stable hash of one capability's merged text and change lines, so a retry
/// after a fix re-checks only the specs whose merged text actually changed.
fn spec_check_hash(after: &str, changes: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(after.as_bytes());
    hasher.update(b"\n");
    hasher.update(changes.join("\n").as_bytes());
    hex_digest(&hasher.finalize())
}

/// A lowercase hex rendering of a digest.
fn hex_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// One blocked-close reason per open drift finding, naming the remedy.
fn open_finding_reasons(entry: &BoardEntry, plan_id: &str) -> Vec<String> {
    entry
        .spec_findings
        .iter()
        .filter(|finding| finding.status == FindingStatus::Open)
        .map(|finding| {
            format!(
                "spec drift {} ({}, {}): \"{}\" — {}. Fix it with plan_update spec_edits, then \
                 plan_spec_finding plan_id={plan_id} finding_id={} status=fixed; or waive it with \
                 plan_spec_finding plan_id={plan_id} finding_id={} status=waived and a reason",
                finding.id,
                finding.capability,
                finding.kind_words(),
                finding.excerpt,
                finding.explanation,
                finding.id,
                finding.id
            )
        })
        .collect()
}

/// A path relative to `repo_root`, with `/` separators.
fn repo_path(repo_root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(repo_root).ok()?;
    let text = relative.to_string_lossy().replace('\\', "/");
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// `/`-separated repo-relative paths for every written file.
fn repo_paths(repo_root: &Path, paths: &[PathBuf]) -> Result<Vec<String>, String> {
    paths
        .iter()
        .map(|path| {
            repo_path(repo_root, path).ok_or_else(|| {
                format!(
                    "OpenSpec file '{}' is outside the repository root '{}'",
                    path.display(),
                    repo_root.display()
                )
            })
        })
        .collect()
}

/// Whether a step's file path touches one `governed_files` entry.
///
/// An entry carrying a glob character is a directory (or file) pattern and
/// matches with [`ownership::glob_matches`], so `crates/x/src/creatures/**`
/// owns every file below that folder. A plain entry is one exact repo path,
/// compared with [`same_repo_path`].
fn governed_hit(path: &str, governed: &str) -> bool {
    if ownership::is_glob(governed) {
        ownership::glob_matches(governed, path)
    } else {
        same_repo_path(path, governed)
    }
}

/// The capabilities whose `governed_files` entries match `paths`, each with
/// the paths that hit it, in config (map) order.
///
/// The one matcher behind both [`PlanBoard::spec_owners`] and the spec-impact
/// gate ([`PlanBoard`]'s `spec_impact_issues`), so a lookup made before a
/// plan is written and the refusal that plan gets can never disagree. A
/// capability with an empty or absent list gates nothing and is skipped.
fn governed_capabilities(
    config: &OpenSpecConfig,
    paths: &[String],
) -> Vec<(String, Vec<String>)> {
    let mut hits = Vec::new();
    for (capability, files) in &config.governed_files {
        let touched: Vec<String> = paths
            .iter()
            .filter(|path| files.iter().any(|file| governed_hit(path, file)))
            .cloned()
            .collect();
        if touched.is_empty() {
            continue;
        }
        hits.push((capability.clone(), touched));
    }
    hits
}

/// Bulleted plain-words lines for a plan's spec changes: one per
/// consolidated requirement change and one per prose edit, each prefixed
/// with its capability.
///
/// Requirement versions a plan revised inside itself collapse the way the
/// close applies them ([`consolidate_revisions`]), and the line names how many
/// earlier versions the requirement's Decisions block will hold. Empty when
/// the plan carries neither a delta nor an edit.
pub fn spec_change_bullets(plan_id: &str, deltas: &[Delta], edits: &[SpecEdit]) -> Vec<String> {
    let mut lines = Vec::new();
    if deltas.is_empty() && edits.is_empty() {
        return lines;
    }
    let (consolidated, superseded) = consolidate_revisions(deltas, plan_id);
    for delta in &consolidated {
        let capability = delta.capability.trim();
        for summary in summary_lines(std::slice::from_ref(delta)) {
            // A consolidated note already ends in the marker; the version count
            // replaces it instead of repeating it.
            let summary = summary
                .strip_suffix(" (revised during plan)")
                .unwrap_or(&summary)
                .to_string();
            let earlier = superseded
                .iter()
                .find(|entry| {
                    entry.capability.trim() == capability
                        && summary.contains(&format!("\"{}\"", entry.requirement))
                })
                .map(|entry| entry.versions.len());
            let mut line = format!("- {capability}: {summary}");
            if let Some(count) = earlier {
                let noun = if count == 1 { "version" } else { "versions" };
                line.push_str(&format!(" (revised during plan, {count} earlier {noun})"));
            }
            lines.push(line);
        }
    }
    for edit in edits {
        lines.push(format!(
            "- {}: {} edited — {}",
            edit.capability.trim(),
            edit.section.trim(),
            edit.change.trim()
        ));
    }
    lines
}

/// Whether two repo-relative paths name the same file: separators are
/// normalized to `/` and leading `./` segments stripped, so a step's
/// path matches a governed entry written either way. Exact paths only —
/// exact entries have no globs; a glob entry matches with
/// [`governed_hit`].
fn same_repo_path(step: &str, governed: &str) -> bool {
    let normalize = |path: &str| {
        path.replace('\\', "/")
            .trim_start_matches("./")
            .to_string()
    };
    normalize(step) == normalize(governed)
}

fn unknown(id: &str) -> String {
    format!("unknown plan '{id}' — plan_list shows the board")
}

fn require_open(entry: &BoardEntry) -> Result<(), String> {
    match entry.status {
        BoardStatus::Open => Ok(()),
        BoardStatus::Closed => Err(format!("plan {} is closed", entry.id)),
        BoardStatus::Abandoned => Err(format!("plan {} was abandoned", entry.id)),
    }
}

/// Whether text carries something shaped like a Git commit hash. Durable
/// learnings must outlive the commit and plan that motivated them.
fn mentions_commit_hash(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| (7..=40).contains(&word.len()))
        .any(|word| {
            word.bytes().all(|b| b.is_ascii_hexdigit())
                && word.bytes().any(|b| b.is_ascii_digit())
                && word.bytes().any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'))
        })
}

/// Single-line, non-empty step texts.
fn clean_steps(steps: &[String]) -> Vec<String> {
    steps
        .iter()
        .map(|s| collapse_whitespace(s))
        .filter(|s| !s.is_empty())
        .collect()
}

/// The file paths a step's text names (`/`-normalized): tokens with a path
/// separator or a code-file extension, minus URLs, a trailing `:line`, and
/// surrounding punctuation or markdown.
fn step_paths(text: &str) -> Vec<String> {
    const EXTS: [&str; 18] = [
        "rs", "ts", "tsx", "toml", "md", "json", "js", "jsx", "css", "html", "py", "go", "yml",
        "yaml", "sql", "sh", "ps1", "svelte",
    ];
    let mut out: Vec<String> = Vec::new();
    for raw in text.split_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '\'' | '"' | '(' | ')' | '[' | ']' | ',' | ';' | '*' | '.' | ':'
            )
        });
        if tok.is_empty() || tok.contains("://") || !tok.chars().any(|c| c.is_alphabetic()) {
            continue;
        }
        let mut tok = tok.replace('\\', "/");
        // Drop a trailing `:42` or `:42:7` location.
        while let Some((head, tail)) = tok.rsplit_once(':') {
            if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
                tok = head.to_string();
            } else {
                break;
            }
        }
        let ext_ok = tok
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && EXTS.contains(&ext));
        let has_sep = tok.contains('/') && tok.rsplit('/').next().is_some_and(|f| f.contains('.'));
        if (ext_ok || has_sep) && !out.contains(&tok) {
            out.push(tok);
        }
    }
    out
}

/// Split `## Acceptance scenarios` sections out of free text (a lead's
/// context): `(the rest, trimmed; the sections' scenarios)`. The context is
/// escaped on write, so a heading left in it would read as prose rather
/// than as the plan's acceptance scenarios. A section runs to the next line
/// the plan parser treats as structure (`# ` or `## `); a line that is not
/// a list item continues the scenario before it.
fn lift_acceptance(text: &str) -> (String, Vec<String>) {
    let mut rest = Vec::new();
    let mut scenarios: Vec<String> = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("## ") {
            inside = heading.trim().eq_ignore_ascii_case("acceptance scenarios");
            if inside {
                continue;
            }
        } else if trimmed.starts_with("# ") {
            inside = false;
        }
        if !inside {
            rest.push(line);
        } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            scenarios.push(trimmed.to_string());
        } else if !trimmed.is_empty() {
            match scenarios.last_mut() {
                Some(last) => {
                    last.push(' ');
                    last.push_str(trimmed);
                }
                None => scenarios.push(trimmed.to_string()),
            }
        }
    }
    (rest.join("\n").trim().to_string(), scenarios)
}

/// Record acceptance scenarios as `- ` bullets in `## Acceptance
/// scenarios`: each collapsed to one line (so it cannot inject a section),
/// a leading list marker dropped, blanks and already recorded ones skipped.
/// Returns whether at least one new scenario was recorded.
fn add_scenarios<'a>(
    plan: &mut PlanFile,
    scenarios: impl IntoIterator<Item = &'a String>,
) -> bool {
    let mut added = false;
    for scenario in scenarios {
        let text = collapse_whitespace(scenario);
        let text = text
            .strip_prefix("- ")
            .or_else(|| text.strip_prefix("* "))
            .unwrap_or(&text)
            .trim();
        if text.is_empty() {
            continue;
        }
        let line = format!("- {text}");
        let recorded = plan
            .acceptance
            .as_deref()
            .is_some_and(|body| body.lines().any(|l| l.trim() == line));
        if !recorded {
            push_line(&mut plan.acceptance, line);
            added = true;
        }
    }
    added
}

/// Append one line to an optional section body.
fn push_line(body: &mut Option<String>, line: String) {
    match body {
        Some(existing) => {
            existing.push('\n');
            existing.push_str(&line);
        }
        None => *body = Some(line),
    }
}

/// `text` cut to `max` chars, with an ellipsis when cut.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn today() -> String {
    crate::tool::memory::format_epoch_date((now_ms() / 1000) as i64)
}

/// `YYYYMMDD-HHMMSS` (UTC) for a report file name. The crate has no chrono
/// dependency; the date half reuses the memory tools' civil date formatter.
fn report_stamp(secs: i64) -> String {
    let date = crate::tool::memory::format_epoch_date(secs).replace('-', "");
    let day_secs = secs.rem_euclid(86_400);
    format!(
        "{date}-{:02}{:02}{:02}",
        day_secs / 3600,
        day_secs % 3600 / 60,
        day_secs % 60
    )
}

/// The spec-hygiene bookkeeping a merged worker leaves on its plan, plus the
/// reads the merge gate (decision D7/D8) makes before it writes anything.
impl PlanBoard {
    /// Record that `step` declared a hand edit of `capability`'s spec file,
    /// with the one-line note the merge gate captured (decision D8).
    ///
    /// Idempotent: a repeated merge or a retried record keeps one entry per
    /// step, capability and note. The close turns each entry into that
    /// capability's spec-level History line.
    pub fn record_declared_spec_edit(
        &self,
        plan_id: &str,
        step: usize,
        capability: &str,
        note: &str,
    ) -> Result<(), String> {
        let capability = capability.trim();
        let note = collapse_whitespace(note);
        if capability.is_empty() {
            return Err("a declared spec edit needs a capability".to_string());
        }
        if note.is_empty() {
            return Err(format!(
                "the declared spec edit of capability '{capability}' needs a note"
            ));
        }
        let _guard = self.guard();
        let mut board = self.load_board()?;
        let stored = board
            .plans
            .iter_mut()
            .find(|candidate| candidate.id == plan_id)
            .ok_or_else(|| unknown(plan_id))?;
        let entry = DeclaredSpecEdit {
            step,
            capability: capability.to_string(),
            note,
        };
        if !stored.declared_spec_edits.contains(&entry) {
            stored.declared_spec_edits.push(entry);
        }
        self.save_board(&board)
    }

    /// The plan's recorded no-spec-impact reason, when it declared one; a
    /// plan without a declaration answers `Ok(None)`.
    pub fn no_spec_impact(&self, plan_id: &str) -> Result<Option<String>, String> {
        let _guard = self.guard();
        let board = self.load_board()?;
        board
            .plans
            .iter()
            .find(|candidate| candidate.id == plan_id)
            .map(|entry| entry.no_spec_impact.clone())
            .ok_or_else(|| unknown(plan_id))
    }

    /// Append a dated entry to the plan's `## Decisions`, the record the merge
    /// gate leaves when it accepts a no-spec-impact confirmation (D7).
    pub fn record_decision(&self, plan_id: &str, text: &str) -> Result<(), String> {
        self.update(
            plan_id,
            PlanEdit {
                decision: Some(text.to_string()),
                ..PlanEdit::default()
            },
        )
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::team_ledger::fake::FakeLedger;
    use crate::openspec::{Requirement, Scenario};

    const CONTEXT: &str =
        "Why: the importer drops rows (src/import.rs).\n## Not a section\nConstraint: keep the CLI flags. Verify: cargo test.";

    fn board(dir: &Path) -> PlanBoard {
        PlanBoard::new(dir.join("plans"), dir.join("reviews"))
    }

    fn draft(title: &str) -> PlanDraft {
        PlanDraft {
            title: title.to_string(),
            goal: "Ship the importer fix".to_string(),
            context: CONTEXT.to_string(),
            steps: vec![
                "**Fix parser** — edit src/import.rs".to_string(),
                "Add tests in tests/import.rs".to_string(),
            ],
            ..Default::default()
        }
    }

    fn create(board: &PlanBoard, title: &str) -> BoardPlan {
        board.create(draft(title)).expect("create")
    }

    /// Stamp `path`'s modification time explicitly. The close-nudge contract is
    /// an mtime comparison, and Windows stamps mtimes from a coarse clock (one
    /// ~15.6 ms tick), so a test that wrote a file "now" and hoped for a
    /// different stamp needed a fixed sleep. A stamp decides the comparison
    /// outright, on any volume, with no wait.
    fn stamp_mtime(path: &Path, when: std::time::SystemTime) {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open the file to stamp its mtime");
        file.set_times(std::fs::FileTimes::new().set_modified(when))
            .expect("stamp the file's mtime");
    }

    fn research_schema(dir: &Path, proposal_requires_research: bool) {
        let openspec = dir.join("openspec");
        let templates = openspec.join("schemas/custom/templates");
        std::fs::create_dir_all(&templates).unwrap();
        for (name, text) in [
            ("proposal.md", "# Proposal\n"),
            ("research.md", "# Research\n\nReplace with findings.\n"),
            ("tasks.md", "# Tasks\n"),
        ] {
            std::fs::write(templates.join(name), text).unwrap();
        }
        let proposal_requires = if proposal_requires_research {
            "[research]"
        } else {
            "[]"
        };
        std::fs::write(
            openspec.join("schemas/custom/schema.yaml"),
            format!(
                "name: custom\nversion: 7\ndescription: Custom research workflow\nartifacts:\n  - id: proposal\n    generates: proposal.md\n    template: proposal.md\n    instruction: Explain the proposal.\n    requires: {proposal_requires}\n  - id: research\n    generates: research.md\n    template: research.md\n    instruction: Investigate and record evidence.\n  - id: tasks\n    generates: tasks.md\n    template: tasks.md\n    instruction: Name verification in every step.\n    requires: [proposal]\napply:\n  requires: [research]\n  tracks: tasks.md\n"
            ),
        )
        .unwrap();
        std::fs::write(
            openspec.join("config.yaml"),
            "schema: custom\ncontext: Project schema context.\ngoverned_files:\n  importer:\n    - src/importer_core.rs\nrules:\n  research:\n    - Cite the inspected files.\n    - Name the evidence.\n",
        )
        .unwrap();
    }

    fn research_section(text: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("research".to_string(), text.to_string())])
    }

    fn requirement(name: &str) -> Requirement {
        Requirement::new(
            name,
            "The system SHALL keep the observable contract.",
            vec![Scenario::new(
                "Contract exercised",
                vec!["the contract is exercised".to_string()],
                vec!["the behavior is observable".to_string()],
                vec![],
            )],
        )
    }

    fn added_delta(capability: &str, requirement_name: &str) -> Delta {
        let mut delta = Delta {
            capability: capability.to_string(),
            ..Delta::default()
        };
        delta.added.push(requirement(requirement_name));
        delta
    }

    fn write_spec(dir: &Path, capability: &str, requirements: &[&str]) {
        let folder = dir.join("openspec").join("specs").join(capability);
        std::fs::create_dir_all(&folder).unwrap();
        let mut spec = Spec::new(capability);
        for name in requirements {
            spec.add_requirement(requirement(name));
        }
        std::fs::write(folder.join("spec.md"), spec.render()).unwrap();
    }

    /// Declare the importer capability's governed files: the
    /// new-capability rule refuses a delta that creates a capability
    /// with no spec until its files are declared in this map. The
    /// declared file is deliberately not one the draft steps name, so
    /// only plans carrying an importer delta are affected.
    fn declare_governed(dir: &Path) {
        let openspec = dir.join("openspec");
        std::fs::create_dir_all(&openspec).unwrap();
        std::fs::write(
            openspec.join("config.yaml"),
            "governed_files:\n  importer:\n    - src/importer_core.rs\n",
        )
        .unwrap();
    }

    fn complete_steps(board: &PlanBoard, id: &str) {
        let step_count = board.get(id).unwrap().steps.len();
        for index in 0..step_count {
            board.tick(id, index, "done").unwrap();
        }
    }

    fn archive_dir(dir: &Path, id: &str, title_slug: &str) -> PathBuf {
        dir.join("openspec")
            .join("changes")
            .join("archive")
            .join(format!("{}-{id}-{title_slug}", today()))
    }

    #[test]
    fn plans_round_trip_through_the_board_and_the_plan_file_parser() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let a = create(&board, "Importer");
        let b = create(&board, "Exporter");
        assert_ne!(a.id, b.id);
        assert_eq!(a.id.len(), 8);
        assert_eq!(a.status, BoardStatus::Open);
        assert_eq!(a.steps[0].header.as_deref(), Some("Fix parser"));
        assert_eq!(a.steps[1].number, 2);

        let edited = board
            .update(
                &a.id,
                PlanEdit {
                    decision: Some("Keep the\nCLI flags".to_string()),
                    context_append: Some("Also: windows paths.".to_string()),
                    add_steps: vec!["Update the docs".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(edited.steps.len(), 3);
        board.tick(&a.id, 0, "merged abc123").unwrap();

        // The kernel's plan-file parser reads the same file: steps, kind,
        // and context survive, and the new sections round-trip.
        let path = dir.path().join("plans").join(format!("{}.md", a.id));
        let parsed = PlanFile::read_from_file(&path).unwrap();
        assert_eq!(parsed.title, "Importer");
        assert_eq!(parsed.kind, PlanKind::Implementation);
        assert_eq!(parsed.steps.len(), 3);
        assert!(parsed.steps[0].done && !parsed.steps[1].done);
        assert!(parsed.context.contains("\\## Not a section"));
        assert!(parsed.context.contains("Also: windows paths."));
        let decisions = parsed.decisions.clone().expect("decisions");
        assert!(decisions.contains(": Keep the CLI flags"), "{decisions}");
        assert!(parsed
            .progress
            .clone()
            .expect("progress")
            .contains("step 1 done: merged abc123"));
        assert_eq!(
            parsed.serialize(),
            PlanFile::parse(&parsed.serialize()).unwrap().serialize()
        );

        // list: open plans in creation order.
        let listed = board.list().unwrap();
        assert_eq!(
            listed.iter().map(|p| p.id.clone()).collect::<Vec<_>>(),
            vec![a.id.clone(), b.id.clone()]
        );
        assert!(board.get(&a.id).unwrap().steps[0].done);
        assert!(board.get("deadbeef").unwrap_err().contains("unknown plan"));
        // board.json is the status record.
        let json = std::fs::read_to_string(dir.path().join("plans/board.json")).unwrap();
        assert!(json.contains("\"open\""), "{json}");
    }

    fn shared_file_plan(board: &PlanBoard) -> BoardPlan {
        board
            .create(PlanDraft {
                steps: vec![
                    "**Game logic** — implement src/game.js and tests/game.test.js".to_string(),
                    "**UI** — render in src/ui.js, importing src/game.js".to_string(),
                    "**Docs** — update README.md".to_string(),
                ],
                ..draft("Game")
            })
            .expect("create")
    }

    #[test]
    fn interfaces_are_recorded_and_carried_into_briefs() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                interfaces: vec!["`src/game.js` — exports `Game` as a named export".to_string()],
                ..draft("Game")
            })
            .unwrap();
        board
            .update(
                &plan.id,
                PlanEdit {
                    interface: Some("`src/ui.js` — default export `render(game)`".to_string()),
                    progress_note: Some("engine committed at abc123, review pending".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        let parsed =
            PlanFile::read_from_file(&dir.path().join("plans").join(format!("{}.md", plan.id)))
                .unwrap();
        let interfaces = parsed.interfaces.clone().expect("interfaces");
        assert_eq!(interfaces.lines().count(), 2, "{interfaces}");
        assert!(interfaces.contains("exports `Game` as a named export"));
        let progress = parsed.progress.clone().expect("progress");
        assert!(
            progress.contains(": engine committed at abc123, review pending"),
            "{progress}"
        );

        let brief = board.brief_for(&plan.id, 1).unwrap();
        assert!(
            brief.contains(
                "## Interfaces
- "
            ),
            "{brief}"
        );
        assert!(brief.contains("named export"), "{brief}");
        assert!(brief.contains("message the lead"), "{brief}");
        assert!(brief.contains("## Context"), "{brief}");
        assert!(!brief.contains("## Progress"), "{brief}");
        assert!(!brief.contains("engine committed"), "{brief}");
        assert!(brief.find("## Interfaces").unwrap() < brief.find("## Steps").unwrap());

        // A plan without contracts has neither the section nor the sentence.
        let bare = create(&board, "Bare");
        let brief = board.brief_for(&bare.id, 1).unwrap();
        assert!(!brief.contains("Interfaces") && !brief.contains("message the lead"));
    }

    #[test]
    fn acceptance_scenarios_are_recorded_kept_and_carried_into_briefs() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["A restart reloads\nevery saved row.".to_string(), " ".to_string()],
                context: format!(
                    "{CONTEXT}\n## Acceptance scenarios\n- Empty cells keep their row\n  in the export.\n## Notes\nSee the issue."
                ),
                ..draft("Importer")
            })
            .unwrap();
        // The heading written into the context becomes the plan's real
        // section; other headings there are still escaped context.
        let text = board.read_markdown(&plan.id).unwrap();
        assert!(
            text.contains(
                "\n## Acceptance scenarios\n- A restart reloads every saved row.\n- Empty cells keep their row in the export.\n"
            ),
            "{text}"
        );
        assert!(!text.contains("\\## Acceptance scenarios"), "{text}");
        assert!(text.contains("\\## Notes\nSee the issue."), "{text}");

        // Later updates and step ticks keep the section; plan_update adds to
        // it (also from appended context) without repeating a scenario.
        board
            .update(
                &plan.id,
                PlanEdit {
                    add_acceptance: vec![
                        "- A restart reloads every saved row.".to_string(),
                        "The CLI flags are unchanged.".to_string(),
                    ],
                    context_append: Some(
                        "Also: windows paths.\n## Acceptance scenarios\n- Windows paths round-trip through the importer."
                            .to_string(),
                    ),
                    decision: Some("use serde".to_string()),
                    add_steps: vec!["Update docs/import.md".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        board.tick(&plan.id, 0, "merged abc123").unwrap();
        board.untick(&plan.id, 0, "reverted").unwrap();
        board.tick(&plan.id, 1, "merged def456").unwrap();
        let parsed =
            PlanFile::read_from_file(&dir.path().join("plans").join(format!("{}.md", plan.id)))
                .unwrap();
        assert_eq!(
            parsed.acceptance.as_deref(),
            Some(
                "- A restart reloads every saved row.\n- Empty cells keep their row in the export.\n- The CLI flags are unchanged.\n- Windows paths round-trip through the importer."
            )
        );
        assert!(parsed.context.ends_with("Also: windows paths."), "{}", parsed.context);
        assert!(!parsed.context.contains("Empty cells"), "{}", parsed.context);

        let brief = board.brief_for(&plan.id, 3).unwrap();
        assert!(
            brief.contains("\n## Acceptance scenarios\n- A restart reloads every saved row.\n"),
            "{brief}"
        );
        assert!(brief.find("## Acceptance scenarios").unwrap() < brief.find("## Steps").unwrap());

        // A plan without scenarios has no section, in its file or its brief.
        let plain = create(&board, "Exporter");
        assert!(!board.read_markdown(&plain.id).unwrap().contains("Acceptance scenarios"));
        assert!(!board.brief_for(&plain.id, 1).unwrap().contains("Acceptance scenarios"));
    }

    #[test]
    fn contract_gate_requires_a_contract_for_shared_paths_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = shared_file_plan(&board);
        let id = &plan.id;

        // Nothing else in flight, re-dispatch of itself, unrelated step: pass.
        board.contract_gate(id, 1, &[]).unwrap();
        board.contract_gate(id, 1, &[1]).unwrap();
        board.contract_gate(id, 2, &[0, 1]).unwrap();

        // Shared src/game.js with step 1 in flight and no contract: refused.
        let err = board.contract_gate(id, 1, &[0]).unwrap_err();
        assert!(err.contains("`src/game.js`"), "{err}");
        assert!(
            err.contains("step 2 shares") && err.contains("with step 1"),
            "{err}"
        );
        assert!(
            err.contains("plan_update") && err.contains("`interface`"),
            "{err}"
        );
        assert!(!err.contains("tests/game.test.js"), "{err}");

        // A step that is not in flight is ignored.
        board.contract_gate(id, 1, &[2]).unwrap();

        // With the contract recorded, it passes.
        board
            .update(
                id,
                PlanEdit {
                    interface: Some("`src/game.js` — exports `Game` (named)".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        board.contract_gate(id, 1, &[0]).unwrap();
    }

    #[test]
    fn integration_step_is_appended_once() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = shared_file_plan(&board);
        assert!(board.ensure_integration_step(&plan.id, &[1, 0]).unwrap());
        assert!(!board.ensure_integration_step(&plan.id, &[1, 0]).unwrap());
        let got = board.get(&plan.id).unwrap();
        assert_eq!(got.steps.len(), 4);
        assert_eq!(got.steps[3].header.as_deref(), Some("Integration check"));
        assert!(!got.steps[3].done);
        let md = board.read_markdown(&plan.id).unwrap();
        assert_eq!(md.matches("Integration check").count(), 2, "{md}"); // step + decision
        assert!(md.contains("because steps 2 and 1 ran in parallel"), "{md}");

        // A done integration step still counts: no second one.
        board.tick(&plan.id, 3, "verified").unwrap();
        assert!(!board.ensure_integration_step(&plan.id, &[0, 1]).unwrap());
        assert_eq!(board.get(&plan.id).unwrap().steps.len(), 4);
    }

    #[test]
    fn open_integration_steps_lists_only_ready_plans() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        // Ready: every step but the Integration check is done.
        let ready = shared_file_plan(&board);
        board.ensure_integration_step(&ready.id, &[0, 1]).unwrap();
        for step in 0..3 {
            board.tick(&ready.id, step, "merged").unwrap();
        }
        // Another step is still undone.
        let pending = shared_file_plan(&board);
        board.ensure_integration_step(&pending.id, &[0, 1]).unwrap();
        board.tick(&pending.id, 0, "merged").unwrap();
        board.tick(&pending.id, 2, "merged").unwrap();
        // No Integration check step: the last undone step is an ordinary one.
        let plain = shared_file_plan(&board);
        board.tick(&plain.id, 0, "merged").unwrap();
        board.tick(&plain.id, 1, "merged").unwrap();
        // Ready, but abandoned.
        let gone = shared_file_plan(&board);
        board.ensure_integration_step(&gone.id, &[0, 1]).unwrap();
        for step in 0..3 {
            board.tick(&gone.id, step, "merged").unwrap();
        }
        board.abandon(&gone.id, "obsolete").unwrap();

        assert_eq!(board.open_integration_steps(), vec![(ready.id.clone(), 3)]);

        // Once ticked, the step is no longer listed.
        board.tick(&ready.id, 3, "verified").unwrap();
        assert!(board.open_integration_steps().is_empty());
    }

    #[test]
    fn create_validates_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let mut no_steps = draft("T");
        no_steps.steps = vec!["  ".to_string()];
        assert!(board
            .create(no_steps)
            .unwrap_err()
            .contains("at least one step"));
        let mut no_context = draft("T");
        no_context.context = " ".to_string();
        assert!(board.create(no_context).is_err());
        let mut bug = draft("T");
        bug.kind = PlanKind::BugFixing;
        assert!(board.create(bug).unwrap_err().contains("bug symptom"));
        assert!(board.list().unwrap().is_empty());
    }

    #[test]
    fn one_refusal_lists_thin_and_spec_impact_issues() {
        let dir = tempfile::tempdir().unwrap();
        let openspec = dir.path().join("openspec");
        std::fs::create_dir_all(&openspec).unwrap();
        std::fs::write(
            openspec.join("config.yaml"),
            "governed_files:\n  importer:\n    - src/import.rs\n",
        )
        .unwrap();
        let board = board(dir.path());
        let mut both = draft("T");
        both.steps = vec![
            "Fix src/import.rs".to_string(),
            "Test the importer".to_string(),
        ];
        let error = board.create(both).unwrap_err();
        assert!(error.contains("plan too thin to resume from"), "{error}");
        assert!(error.contains("step 2 names no file path"), "{error}");
        assert!(error.contains("spec impact not covered"), "{error}");
        assert!(error.contains("'src/import.rs'"), "{error}");
        assert!(board.list().unwrap().is_empty());
    }

    #[test]
    fn create_applies_the_create_plan_resumability_checks() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let mut thin = draft("T");
        thin.context = "fix crash".to_string();
        assert!(board
            .create(thin)
            .unwrap_err()
            .contains("too thin to resume"));
        let mut pathless = draft("T");
        pathless.steps = vec!["Do the thing".to_string()];
        assert!(board
            .create(pathless)
            .unwrap_err()
            .contains("names no file path"));
        let mut bug = draft("T");
        bug.kind = PlanKind::BugFixing;
        bug.bug = Some("rows vanish".to_string());
        bug.context =
            "Why: the importer drops rows in src/import.rs when a cell is empty.".to_string();
        assert!(board
            .create(bug)
            .unwrap_err()
            .contains("regression-test design"));
        assert!(board.list().unwrap().is_empty());
    }

    #[test]
    fn brief_for_composes_the_worker_header_and_refuses_bad_targets() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                kind: PlanKind::BugFixing,
                bug: Some("rows vanish".to_string()),
                ..draft("Importer")
            })
            .unwrap();
        board
            .update(
                &plan.id,
                PlanEdit {
                    decision: Some("use serde".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        let brief = board.brief_for(&plan.id, 2).unwrap();
        assert!(brief.contains("# Plan: Importer"));
        assert!(brief.contains("Goal: Ship the importer fix"));
        assert!(brief.contains("Kind: bug_fixing"));
        assert!(brief.contains("Bug symptom: rows vanish"));
        assert!(brief.contains("Constraint: keep the CLI flags."));
        assert!(brief.contains("use serde"));
        assert!(brief.contains("- [ ] 1. Fix parser"));
        assert!(brief.contains("- [ ] 2. Add tests in tests/import.rs  <- your step"));
        assert!(brief.contains("## Your step (2)\nAdd tests in tests/import.rs"));
        assert!(brief.contains(&format!(
            "You are working on step 2 of plan Importer ({}); other steps are handled separately.",
            plan.id
        )));

        assert!(board
            .brief_for("nope0000", 1)
            .unwrap_err()
            .contains("unknown plan"));
        assert!(board
            .brief_for(&plan.id, 0)
            .unwrap_err()
            .contains("no step 0"));
        assert!(board
            .brief_for(&plan.id, 3)
            .unwrap_err()
            .contains("no step 3"));
        board.tick(&plan.id, 0, "done").unwrap();
        assert!(board
            .brief_for(&plan.id, 1)
            .unwrap_err()
            .contains("already done"));
        assert!(board
            .brief_for(&plan.id, 2)
            .unwrap()
            .contains("- [x] 1. Fix parser"));

        board.abandon(&plan.id, "obsolete").unwrap();
        assert!(board
            .brief_for(&plan.id, 2)
            .unwrap_err()
            .contains("abandoned"));
    }

    #[test]
    fn brief_for_tells_the_worker_about_plan_read() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Importer");
        let brief = board.brief_for(&plan.id, 1).unwrap();
        let reference = PLAN_READ_TOOL_GUIDANCE;
        assert!(brief.contains(reference), "{brief}");
        assert!(brief.find(reference).unwrap() < brief.find("## Context").unwrap());
    }

    #[test]
    fn worker_view_reads_the_plan_as_it_is_now() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Importer");
        let dispatched = board.brief_for(&plan.id, 1).unwrap();
        assert!(!dispatched.contains("use the current serde API"));
        board
            .update(
                &plan.id,
                PlanEdit {
                    decision: Some("use the current serde API".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        let current = board.worker_view(&plan.id, 1).unwrap();
        assert!(current.contains("use the current serde API"), "{current}");
        assert!(current.contains("## Your step (1)"), "{current}");
    }

    #[test]
    fn worker_view_works_after_the_step_is_done() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Importer");
        board.tick(&plan.id, 0, "done").unwrap();
        assert!(board.brief_for(&plan.id, 1).unwrap_err().contains("already done"));
        let current = board.worker_view(&plan.id, 1).unwrap();
        assert!(current.contains("- [x] 1. Fix parser  <- your step"), "{current}");
        board.abandon(&plan.id, "obsolete").unwrap();
        assert!(board.brief_for(&plan.id, 1).unwrap_err().contains("abandoned"));
        assert!(board.worker_view(&plan.id, 1).unwrap().contains("## Your step (1)"));
    }

    #[test]
    fn edit_observer_reports_worker_visible_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["Existing scenario".to_string()],
                ..draft("Importer")
            })
            .unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        board.set_edit_observer(Box::new(move |id, kinds| {
            recorded
                .lock()
                .unwrap()
                .push((id.to_string(), kinds.to_vec()));
        }));
        board
            .update(
                &plan.id,
                PlanEdit {
                    decision: Some("use serde".to_string()),
                    interface: Some("src/import.rs exports parse".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            &[(plan.id.clone(), vec!["decision", "interface"])]
        );

        board
            .update(
                &plan.id,
                PlanEdit {
                    progress_note: Some("committed abc123".to_string()),
                    add_acceptance: vec!["Existing scenario".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1);

        board
            .update(
                &plan.id,
                PlanEdit {
                    add_acceptance: vec!["A new observable scenario".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].0, plan.id);
        assert_eq!(calls[1].1, vec!["acceptance"]);
    }

    #[test]
    fn capability_spec_uses_the_boards_openspec_directory() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        write_spec(dir.path(), "tier-ladder", &["Workers climb"]);
        let spec = board.capability_spec("tier-ladder").unwrap().unwrap();
        assert!(spec.contains("Workers climb"), "{spec}");
        assert!(board.capability_spec("missing-capability").unwrap().is_none());
        assert!(board.capability_spec("../x").is_err());
    }

    #[test]
    fn tick_untick_and_progress() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Importer");
        assert!(board.tick(&plan.id, 0, "merged  abc\nreviewed").unwrap());
        assert!(!board.tick(&plan.id, 0, "again").unwrap(), "already done");
        assert!(board
            .tick(&plan.id, 5, "x")
            .unwrap_err()
            .contains("no step 6"));
        assert!(board.untick(&plan.id, 0, "reverted merge").unwrap());
        assert!(!board.untick(&plan.id, 0, "again").unwrap(), "already open");
        assert!(!board.get(&plan.id).unwrap().steps[0].done);
        let text = board.read_markdown(&plan.id).unwrap();
        assert!(text.contains("## Progress"), "{text}");
        assert!(text.contains("step 1 done: merged abc reviewed"), "{text}");
        assert!(text.contains("step 1 reopened: reverted merge"), "{text}");
    }

    #[tokio::test]
    async fn try_close_not_ready_blocked_and_closed() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Importer");

        let passing = FakeLedger::passing();
        board.tick(&plan.id, 0, "ok").unwrap();
        let CloseOutcome::NotReady { reasons } = board.try_close(&plan.id, &passing).await else {
            panic!("an undone step must not close");
        };
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("step 2"), "{reasons:?}");

        board.tick(&plan.id, 1, "ok").unwrap();
        let blocked = FakeLedger::blocked(&["w1abcdef is working"]);
        let CloseOutcome::Blocked { reasons } = board.try_close(&plan.id, &blocked).await else {
            panic!("a blocked review must not close");
        };
        assert_eq!(reasons, vec!["w1abcdef is working".to_string()]);
        assert_eq!(board.get(&plan.id).unwrap().status, BoardStatus::Open);
        assert!(!dir.path().join("reviews").exists());

        let CloseOutcome::Closed { report_path, .. } = board.try_close(&plan.id, &passing).await
        else {
            panic!("a ready plan closes");
        };
        let report = std::fs::read_to_string(&report_path).unwrap();
        assert!(report.starts_with("## Verdict: PASS"));
        let name = Path::new(&report_path)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with(&format!("team-{}-", plan.id)) && name.ends_with(".md"),
            "{name}"
        );
        let closed = board.get(&plan.id).unwrap();
        assert_eq!(closed.status, BoardStatus::Closed);
        assert_eq!(closed.report_path.as_deref(), Some(report_path.as_str()));
        assert!(closed.closed_at_ms.is_some());
        // Closing again reports the same report; the plan stays on disk.
        assert_eq!(
            board.try_close(&plan.id, &passing).await,
            CloseOutcome::Closed {
                report_path: report_path.clone(),
                retired_notes: 0,
                knowledge_nudge: false,
                spec_changes: Vec::new(),
                spec_commit: None,
            }
        );
        assert!(dir
            .path()
            .join("plans")
            .join(format!("{}.md", plan.id))
            .exists());
        assert!(board
            .update(&plan.id, PlanEdit::default())
            .unwrap_err()
            .contains("closed"));

        // Reverting a merged step reopens the plan.
        assert!(board.untick(&plan.id, 1, "revert").unwrap());
        let reopened = board.get(&plan.id).unwrap();
        assert_eq!(reopened.status, BoardStatus::Open);
        assert_eq!(reopened.report_path, None);
    }

    #[tokio::test]
    async fn closing_retires_plan_scoped_notes_into_the_report() {
        use crate::memory::{HashEmbedder, Memory, MemoryStore, MemoryTier};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let board = board(dir.path()).with_memory(store.clone());
        let plan = create(&board, "Importer");
        let mut note = Memory::new(
            MemoryTier::Episodic,
            "SPEC: game contract",
            "src/game.js exports Game as a named export",
            100,
        );
        note.data =
            serde_json::json!({"plan_scoped": true, "plan_ids": [plan.id], "branch": false});
        store.write(note).await.unwrap();
        board.tick(&plan.id, 0, "ok").unwrap();
        board.tick(&plan.id, 1, "ok").unwrap();
        let CloseOutcome::Closed {
            report_path,
            retired_notes,
            ..
        } = board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("expected a close");
        };
        assert_eq!(retired_notes, 1);
        let report = std::fs::read_to_string(&report_path).unwrap();
        assert!(report.starts_with("## Verdict: PASS"), "{report}");
        assert!(
            report.contains("## Plan notes (retired at close)"),
            "{report}"
        );
        assert!(
            report.contains("exports Game as a named export"),
            "{report}"
        );
    }

    #[tokio::test]
    async fn bug_fixing_plans_need_a_regression_test_to_close() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                kind: PlanKind::BugFixing,
                bug: Some("rows vanish".to_string()),
                context: format!(
                    "{CONTEXT} Regression test: importer_keeps_rows in tests/import.rs fails without the fix."
                ),
                steps: vec!["Fix src/import.rs".to_string()],
                ..draft("Bug")
            })
            .unwrap();
        board.tick(&plan.id, 0, "merged").unwrap();
        let ledger = FakeLedger::passing();
        let CloseOutcome::Blocked { reasons } = board.try_close(&plan.id, &ledger).await else {
            panic!("no regression test recorded");
        };
        assert!(reasons[0].contains("regression test"), "{reasons:?}");
        assert!(reasons[0].contains("plan_update"), "{reasons:?}");

        board
            .update(
                &plan.id,
                PlanEdit {
                    regression_test: Some("importer_keeps_rows".to_string()),
                    landed_design: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let CloseOutcome::Blocked { reasons } = board.try_close(&plan.id, &ledger).await else {
            panic!("landed design needs its context amendment");
        };
        assert!(reasons[0].contains("Landed design"), "{reasons:?}");

        board
            .update(
                &plan.id,
                PlanEdit {
                    context_append: Some("Landed design — parser split in two.".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(matches!(
            board.try_close(&plan.id, &ledger).await,
            CloseOutcome::Closed { .. }
        ));
    }

    #[test]
    fn abandon_closes_without_review_and_records_why() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Importer");
        let done = board
            .abandon(&plan.id, "superseded by\nthe rewrite")
            .unwrap();
        assert_eq!(done.status, BoardStatus::Abandoned);
        assert!(done.closed_at_ms.is_some());
        assert!(board
            .read_markdown(&plan.id)
            .unwrap()
            .contains("abandoned: superseded by the rewrite"));
        assert!(board
            .abandon(&plan.id, "again")
            .unwrap_err()
            .contains("abandoned"));
        assert!(board.tick(&plan.id, 0, "x").is_err());
    }

    #[test]
    fn list_orders_open_plans_before_recently_closed_ones() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let first = create(&board, "First");
        let second = create(&board, "Second");
        let third = create(&board, "Third");
        board.abandon(&first.id, "no").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        board.abandon(&third.id, "no").unwrap();
        let ids: Vec<String> = board.list().unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![second.id, third.id, first.id]);
    }

    #[test]
    fn tail_summary_is_compact_and_lists_undone_steps() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        assert_eq!(board.tail_summary(), "# PLAN BOARD\nNo open plans.\n");
        let plan = create(&board, "Importer");
        board.tick(&plan.id, 0, "ok").unwrap();
        let gone = create(&board, "Gone");
        board.abandon(&gone.id, "no").unwrap();
        assert_eq!(
            board.tail_summary(),
            format!(
                "# PLAN BOARD\n- {} \"Importer\" 1/2 done; todo 2\n",
                plan.id
            )
        );
        for n in 0..9 {
            create(&board, &format!("Extra {n}"));
        }
        let tail = board.tail_summary();
        assert!(tail.contains("... and 2 more (plan_list)"), "{tail}");
    }

    #[tokio::test]
    async fn external_close_nudges_without_a_new_durable_learning() {
        use crate::memory::{HashEmbedder, Memory, MemoryStore, MemoryTier};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let board = board(dir.path()).with_memory(store.clone());
        board.set_external_lead_attached(true);

        let mut old = Memory::new(
            MemoryTier::Semantic,
            "SPEC: Existing importer contract",
            "Rows retain their source order.",
            100,
        );
        old.created_at = 1;
        store.write(old).await.unwrap();
        let plan = create(&board, "Importer");
        board.tick(&plan.id, 0, "ok").unwrap();
        board.tick(&plan.id, 1, "ok").unwrap();
        let ledger = FakeLedger::passing();

        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&plan.id, &ledger).await
        else {
            panic!("an old learning must not stop the close");
        };
        assert!(
            knowledge_nudge,
            "an old learning must not clear the nudge"
        );

        let second = create(&board, "Second importer");
        board.tick(&second.id, 0, "ok").unwrap();
        board.tick(&second.id, 1, "ok").unwrap();

        let mut note = Memory::new(
            MemoryTier::Episodic,
            "SPEC: Importer decision",
            "Use the parser selected for this plan.",
            (now_ms() / 1000) as i64,
        );
        note.data = serde_json::json!({"plan_scoped": true, "plan_ids": [second.id]});
        store.write(note).await.unwrap();
        store
            .write(Memory::new(
                MemoryTier::Semantic,
                "PLAN: Importer",
                "Automatic plan digest, not a durable learning.",
                (now_ms() / 1000) as i64,
            ))
            .await
            .unwrap();
        store
            .write(Memory::new(
                MemoryTier::Semantic,
                "REVIEW: Importer",
                "Automatic review digest, not a durable learning.",
                (now_ms() / 1000) as i64,
            ))
            .await
            .unwrap();
        store
            .write(Memory::new(
                MemoryTier::Semantic,
                "SPEC: Commit-bound importer note",
                "Recorded in commit 435c399e, so this is not durable.",
                (now_ms() / 1000) as i64,
            ))
            .await
            .unwrap();
        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&second.id, &ledger).await
        else {
            panic!("non-durable notes must not stop the close");
        };
        assert!(
            knowledge_nudge,
            "plan-scoped and commit-bound notes are not durable"
        );

        let third = create(&board, "Third importer");
        board.tick(&third.id, 0, "ok").unwrap();
        board.tick(&third.id, 1, "ok").unwrap();
        store
            .write(Memory::new(
                MemoryTier::Semantic,
                "DECISION: Keep importer rows ordered",
                "Preserve source order because downstream imports depend on it.",
                (now_ms() / 1000) as i64,
            ))
            .await
            .unwrap();
        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&third.id, &ledger).await
        else {
            panic!("a durable record must not stop the close");
        };
        assert!(
            !knowledge_nudge,
            "a fresh durable record must clear the nudge"
        );
    }

    /// A plan whose spec changes already describe the behaviour, and that
    /// recorded no decision, settled nothing beyond the spec: the close must
    /// not ask for a record that would only restate it (plan fb2770b8).
    #[tokio::test]
    async fn a_specced_plan_without_decisions_closes_without_a_nudge() {
        use crate::memory::{HashEmbedder, MemoryStore};

        let dir = tempfile::tempdir().unwrap();
        declare_governed(dir.path());
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let board = board(dir.path()).with_memory(store);
        board.set_external_lead_attached(true);
        let plan = board
            .create(PlanDraft {
                spec_deltas: vec![added_delta("importer", "Preserve source rows")],
                ..draft("Specced importer")
            })
            .unwrap();
        complete_steps(&board, &plan.id);

        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("a specced plan closes without a record");
        };
        assert!(
            !knowledge_nudge,
            "the spec changes already carry the behaviour"
        );
    }

    /// The same specced plan that DID settle a decision still asks for a
    /// record: a decision is exactly what the spec cannot show (plan
    /// fb2770b8).
    #[tokio::test]
    async fn a_specced_plan_with_a_decision_is_still_nudged() {
        use crate::memory::{HashEmbedder, MemoryStore};

        let dir = tempfile::tempdir().unwrap();
        declare_governed(dir.path());
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let board = board(dir.path()).with_memory(store);
        board.set_external_lead_attached(true);
        let plan = board
            .create(PlanDraft {
                spec_deltas: vec![added_delta("importer", "Preserve source rows")],
                ..draft("Specced importer")
            })
            .unwrap();
        board
            .update(
                &plan.id,
                PlanEdit {
                    decision: Some(
                        "Reuse the existing parser instead of writing a second one.".to_string(),
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
        complete_steps(&board, &plan.id);

        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("a specced plan closes without a record");
        };
        assert!(
            knowledge_nudge,
            "a recorded decision is what the spec cannot show"
        );
    }

    #[tokio::test]
    async fn an_in_app_close_never_nudges() {
        use crate::memory::{HashEmbedder, MemoryStore};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let board = board(dir.path()).with_memory(store);
        let plan = create(&board, "Importer");
        board.tick(&plan.id, 0, "ok").unwrap();
        board.tick(&plan.id, 1, "ok").unwrap();
        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("an in-app plan closes");
        };
        assert!(
            !knowledge_nudge,
            "no external lead is attached, so no nudge"
        );
    }

    #[tokio::test]
    async fn external_research_close_also_nudges_without_a_learning() {
        use crate::memory::{HashEmbedder, MemoryStore};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let board = board(dir.path()).with_memory(store);
        board.set_external_lead_attached(true);
        let plan = board
            .create(PlanDraft {
                kind: PlanKind::Research,
                steps: vec!["Investigate the importer (no-code research)".to_string()],
                ..draft("Research importer")
            })
            .unwrap();
        board.tick(&plan.id, 0, "ok").unwrap();
        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("a research plan closes without a record");
        };
        assert!(knowledge_nudge, "research plans are nudged too");
    }

    #[tokio::test]
    async fn amended_knowledge_clears_the_close_nudge() {
        use crate::memory::{HashEmbedder, Memory, MemoryStore, MemoryTier};

        let dir = tempfile::tempdir().unwrap();
        let knowledge = Arc::new(KnowledgeStore::new(dir.path().join("knowledge")));
        std::fs::create_dir_all(knowledge.dir().join("spec")).unwrap();
        let path = knowledge.dir().join("spec/importer.md");
        std::fs::write(&path, "# SPEC: Importer\n\nOriginal contract.\n").unwrap();
        // Stamp the record's file an hour BEFORE the plan exists instead of
        // sleeping past the filesystem's mtime tick: the nudge compares mtimes,
        // so an explicit stamp decides it on every volume.
        let before_the_plan = std::time::SystemTime::now() - std::time::Duration::from_secs(3_600);
        stamp_mtime(&path, before_the_plan);
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let mut record = Memory::new(
            MemoryTier::Semantic,
            "SPEC: Importer",
            "Original contract.",
            100,
        );
        record.created_at = 1;
        record.data = serde_json::json!({"rel_path": "spec/importer.md"});
        store.write(record).await.unwrap();
        let board = board(dir.path())
            .with_memory(store)
            .with_knowledge(knowledge);
        board.set_external_lead_attached(true);
        let plan = create(&board, "Importer");
        board.tick(&plan.id, 0, "ok").unwrap();
        board.tick(&plan.id, 1, "ok").unwrap();
        let ledger = FakeLedger::passing();
        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&plan.id, &ledger).await
        else {
            panic!("an unamended record must not stop the close");
        };
        assert!(knowledge_nudge, "the record predates the plan");

        let second = create(&board, "Second importer");
        board.tick(&second.id, 0, "ok").unwrap();
        board.tick(&second.id, 1, "ok").unwrap();
        // The amendment must carry an mtime AFTER the second plan's creation
        // time. Stamp it explicitly (an hour ahead) rather than sleeping past
        // the filesystem's coarse mtime tick.
        std::fs::write(&path, "# SPEC: Importer\n\nAmended durable contract.\n").unwrap();
        let after_the_plan = std::time::SystemTime::now() + std::time::Duration::from_secs(3_600);
        stamp_mtime(&path, after_the_plan);
        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&second.id, &ledger).await
        else {
            panic!("an amendment must not stop the close");
        };
        assert!(
            !knowledge_nudge,
            "an amendment after the plan was created is durable"
        );
    }

    #[test]
    fn spec_delta_refuses_modified_requirement_missing_from_the_current_spec() {
        let dir = tempfile::tempdir().unwrap();
        write_spec(dir.path(), "importer", &["Existing"]);
        let board = board(dir.path());
        let mut delta = Delta {
            capability: "importer".to_string(),
            ..Delta::default()
        };
        delta.modified.push(requirement("Missing requirement"));
        let error = board
            .create(PlanDraft {
                spec_deltas: vec![delta],
                ..draft("Invalid delta")
            })
            .unwrap_err();
        assert!(
            error.contains("MODIFIED requirement 'Missing requirement' does not exist"),
            "{error}"
        );
        assert!(board.list().unwrap().is_empty());
    }

    #[test]
    fn spec_delta_refuses_a_duplicate_added_requirement() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let mut delta = added_delta("importer", "Duplicate");
        delta.added.push(requirement("Duplicate"));
        let error = board
            .create(PlanDraft {
                spec_deltas: vec![delta],
                ..draft("Duplicate delta")
            })
            .unwrap_err();
        assert!(
            error.contains("ADDED requirement 'Duplicate' already exists"),
            "{error}"
        );
    }

    #[test]
    fn spec_delta_refuses_non_normative_text_and_incomplete_scenarios() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let mut delta = added_delta("importer", "Invalid");
        delta.added[0].text = "The system keeps the contract.".to_string();
        let error = board
            .create(PlanDraft {
                spec_deltas: vec![delta.clone()],
                ..draft("Non normative")
            })
            .unwrap_err();
        assert!(error.contains("must contain SHALL or MUST"), "{error}");

        let mut delta = added_delta("importer", "Invalid");
        delta.added[0].scenarios = vec![Scenario::new(
            "Missing condition",
            vec![],
            vec!["a result".to_string()],
            vec![],
        )];
        let error = board
            .create(PlanDraft {
                spec_deltas: vec![delta.clone()],
                ..draft("Missing when")
            })
            .unwrap_err();
        assert!(error.contains("is missing WHEN"), "{error}");

        delta.added[0].scenarios[0].when = vec!["a condition".to_string()];
        delta.added[0].scenarios[0].then.clear();
        let error = board
            .create(PlanDraft {
                spec_deltas: vec![delta],
                ..draft("Missing then")
            })
            .unwrap_err();
        assert!(error.contains("is missing THEN"), "{error}");
    }

    #[test]
    fn plan_update_can_modify_a_requirement_added_by_an_earlier_delta() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed(dir.path());
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["The lead's observable outcome remains unchanged.".to_string()],
                spec_deltas: vec![added_delta("importer", "Rows survive")],
                ..draft("Sequential deltas")
            })
            .unwrap();
        let before_update = board.read_markdown(&plan.id).unwrap();
        let mut modified = Delta {
            capability: "importer".to_string(),
            ..Delta::default()
        };
        modified.modified.push(requirement("Rows survive"));
        modified.modified[0].text = "The system MUST retain every imported row.".to_string();
        // A second version of a requirement this plan already changed must say
        // why the first was rejected (D5).
        modified.modified[0].revised_because =
            "the earlier rule lost rows on re-import".to_string();
        let updated = board
            .update(
                &plan.id,
                PlanEdit {
                    spec_deltas: vec![modified],
                    ..PlanEdit::default()
                },
            )
            .unwrap();
        assert_eq!(updated.spec_deltas.len(), 2);
        let markdown = board.read_markdown(&plan.id).unwrap();
        let acceptance = |doc: &str| {
            doc.split("## Acceptance scenarios\n")
                .nth(1)
                .and_then(|rest| rest.split("\n## ").next())
                .expect("lead-authored acceptance section")
                .to_string()
        };
        assert_eq!(acceptance(&markdown), acceptance(&before_update));
        assert!(!acceptance(&markdown).contains("OpenSpec"), "{markdown}");
        assert!(markdown.contains("#### ADDED Requirements"), "{markdown}");
        assert!(markdown.contains("#### MODIFIED Requirements"), "{markdown}");
        assert!(markdown.contains("MUST retain every imported row"), "{markdown}");
    }

    #[test]
    fn delta_scenarios_alone_satisfy_the_high_risk_acceptance_contract() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed(dir.path());
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                acceptance: vec![],
                spec_deltas: vec![added_delta("importer", "Rows survive")],
                ..draft("Delta acceptance")
            })
            .unwrap();
        let markdown = board.read_markdown(&plan.id).unwrap();
        assert!(!markdown.contains("## Acceptance scenarios"), "{markdown}");
        let spec_changes = markdown
            .split("## Spec changes\n")
            .nth(1)
            .and_then(|rest| rest.split("\n## ").next())
            .expect("spec changes section");
        assert!(spec_changes.contains("Scenario: Contract exercised"), "{markdown}");
        assert!(spec_changes.contains("- **WHEN**"), "{markdown}");
        assert!(spec_changes.contains("- **THEN**"), "{markdown}");
        let brief = board.brief_for(&plan.id, 1).unwrap();
        assert!(!brief.contains("## Acceptance scenarios"), "{brief}");
        assert!(brief.contains("Contract exercised"), "{brief}");
        assert!(brief.contains("## Spec changes"), "{brief}");
    }

    #[test]
    fn board_json_round_trips_deltas_and_plan_rewrites_keep_spec_changes() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed(dir.path());
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                spec_deltas: vec![added_delta("importer", "Rows survive")],
                ..draft("Persistent deltas")
            })
            .unwrap();
        board
            .update(
                &plan.id,
                PlanEdit {
                    progress_note: Some("implemented".to_string()),
                    ..PlanEdit::default()
                },
            )
            .unwrap();
        let stored: BoardFile = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("plans").join(BOARD_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(stored.plans[0].spec_deltas, plan.spec_deltas);
        let markdown = board.read_markdown(&plan.id).unwrap();
        assert_eq!(markdown.matches("## Spec changes").count(), 1, "{markdown}");
        let reopened = PlanBoard::new(dir.path().join("plans"), dir.path().join("reviews"))
            .get(&plan.id)
            .unwrap();
        assert_eq!(reopened.spec_deltas, plan.spec_deltas);
        assert_eq!(
            reopened.spec_deltas[0].added[0].scenarios[0].when,
            vec!["the contract is exercised".to_string()]
        );
    }

    #[test]
    fn built_in_schema_preserves_existing_plan_and_dispatch_behaviour() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Existing style");
        assert_eq!(plan.schema, "spec-driven@1");
        assert!(plan.sections.is_empty());
        assert!(board.dispatch_blockers(&plan.id).unwrap().is_empty());
        let markdown = board.read_markdown(&plan.id).unwrap();
        assert!(!markdown.contains("## Project context"));
        assert!(markdown.contains("## Steps"));
    }

    #[tokio::test]
    async fn close_with_added_delta_merges_the_spec_and_writes_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed(dir.path());
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                title: "Added capability".to_string(),
                goal: "Keep imports lossless".to_string(),
                context: "Why: imported rows must retain their source data.".to_string(),
                spec_deltas: vec![added_delta("importer", "Preserve source rows")],
                ..draft("Added capability")
            })
            .unwrap();
        board
            .update(
                &plan.id,
                PlanEdit {
                    decision: Some("Use the existing parser".to_string()),
                    interface: Some("src/import.rs keeps its public API".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        complete_steps(&board, &plan.id);

        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let spec = std::fs::read_to_string(
            dir.path().join("openspec/specs/importer/spec.md"),
        )
        .unwrap();
        assert!(spec.contains("### Requirement: Preserve source rows"), "{spec}");

        let archive = archive_dir(dir.path(), &plan.id, "added-capability");
        for relative in [
            "proposal.md",
            "design.md",
            "tasks.md",
            "specs/importer/spec.md",
            ".openspec.yaml",
        ] {
            assert!(archive.join(relative).is_file(), "missing {relative}");
        }
        let proposal = std::fs::read_to_string(archive.join("proposal.md")).unwrap();
        assert!(proposal.contains("Keep imports lossless"), "{proposal}");
        assert!(proposal.contains("Why: imported rows"), "{proposal}");
        let design = std::fs::read_to_string(archive.join("design.md")).unwrap();
        assert!(design.contains("Use the existing parser"), "{design}");
        assert!(design.contains("src/import.rs keeps its public API"), "{design}");
        let tasks = std::fs::read_to_string(archive.join("tasks.md")).unwrap();
        assert_eq!(tasks.matches("- [x]").count(), 2, "{tasks}");
        assert!(!tasks.contains("- [ ]"), "{tasks}");
        let delta = std::fs::read_to_string(archive.join("specs/importer/spec.md")).unwrap();
        assert!(delta.starts_with("## ADDED Requirements\n"), "{delta}");
        assert!(delta.contains("### Requirement: Preserve source rows"), "{delta}");
        let metadata: BTreeMap<String, String> = serde_norway::from_str(
            &std::fs::read_to_string(archive.join(".openspec.yaml")).unwrap(),
        )
        .unwrap();
        assert_eq!(metadata.get("schema").map(String::as_str), Some("spec-driven"));
        assert_eq!(metadata.get("mnemo_plan"), Some(&plan.id));
    }

    #[tokio::test]
    async fn close_applies_modified_removed_and_renamed_requirements() {
        let dir = tempfile::tempdir().unwrap();
        write_spec(dir.path(), "importer", &["Modify me", "Remove me", "Rename me"]);
        let board = board(dir.path());
        let mut modified = requirement("Modify me");
        modified.text = "The system MUST retain every imported row.".to_string();
        let delta = Delta {
            capability: "importer".to_string(),
            modified: vec![modified],
            removed: vec![crate::openspec::RemovedRequirement {
                requirement: "Remove me".to_string(),
                reason: "The legacy behavior is obsolete.".to_string(),
            }],
            renamed: vec![crate::openspec::RenamedRequirement {
                from: "Rename me".to_string(),
                to: "Renamed requirement".to_string(),
            }],
            ..Default::default()
        };
        let plan = board
            .create(PlanDraft {
                spec_deltas: vec![delta],
                ..draft("Update capability")
            })
            .unwrap();
        complete_steps(&board, &plan.id);

        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let spec = std::fs::read_to_string(
            dir.path().join("openspec/specs/importer/spec.md"),
        )
        .unwrap();
        assert!(spec.contains("The system MUST retain every imported row."), "{spec}");
        assert!(!spec.contains("### Requirement: Remove me"), "{spec}");
        assert!(!spec.contains("### Requirement: Rename me\n"), "{spec}");
        assert!(spec.contains("### Requirement: Renamed requirement"), "{spec}");
        let delta = std::fs::read_to_string(
            archive_dir(dir.path(), &plan.id, "update-capability")
                .join("specs/importer/spec.md"),
        )
        .unwrap();
        assert!(delta.contains("## MODIFIED Requirements"), "{delta}");
        assert!(delta.contains("## REMOVED Requirements"), "{delta}");
        assert!(delta.contains("The legacy behavior is obsolete."), "{delta}");
        assert!(delta.contains("## RENAMED Requirements"), "{delta}");
        assert!(delta.contains("FROM: Rename me\nTO: Renamed requirement"), "{delta}");
    }

    #[tokio::test]
    async fn conflicting_delta_blocks_close_and_writes_no_openspec_files() {
        let dir = tempfile::tempdir().unwrap();
        write_spec(dir.path(), "importer", &["Original requirement"]);
        let board = board(dir.path());
        let delta = Delta {
            capability: "importer".to_string(),
            modified: vec![requirement("Original requirement")],
            ..Default::default()
        };
        let plan = board
            .create(PlanDraft {
                spec_deltas: vec![delta],
                ..draft("Conflicting delta")
            })
            .unwrap();
        complete_steps(&board, &plan.id);
        write_spec(dir.path(), "importer", &["Replacement requirement"]);
        let spec_path = dir.path().join("openspec/specs/importer/spec.md");
        let before = std::fs::read(&spec_path).unwrap();

        let CloseOutcome::Blocked { reasons } =
            board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("a stale delta must block the close");
        };
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        for expected in ["importer", "MODIFIED", "Original requirement", "plan_update"] {
            assert!(reasons[0].contains(expected), "missing {expected}: {reasons:?}");
        }
        assert_eq!(std::fs::read(&spec_path).unwrap(), before);
        assert!(!dir.path().join("openspec/changes").exists());
        assert_eq!(board.get(&plan.id).unwrap().status, BoardStatus::Open);
    }

    #[tokio::test]
    async fn close_without_deltas_writes_no_openspec_files() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Ordinary plan");
        complete_steps(&board, &plan.id);

        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        assert!(!dir.path().join("openspec").exists());
    }

    #[tokio::test]
    async fn close_with_custom_schema_archives_its_plan_sections() {
        let dir = tempfile::tempdir().unwrap();
        research_schema(dir.path(), true);
        let board = board(dir.path());
        let plan = board
            .create_with_sections(
                PlanDraft {
                    spec_deltas: vec![added_delta("importer", "Preserve source rows")],
                    ..draft("Custom archive")
                },
                research_section("Inspected src/import.rs: rows retain their source order."),
            )
            .unwrap();
        complete_steps(&board, &plan.id);

        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let archive = archive_dir(dir.path(), &plan.id, "custom-archive");
        let research = std::fs::read_to_string(archive.join("research.md")).unwrap();
        assert_eq!(
            research,
            "Inspected src/import.rs: rows retain their source order.\n"
        );
        assert!(archive.join("proposal.md").is_file());
        assert!(archive.join("tasks.md").is_file());
        let metadata: BTreeMap<String, String> = serde_norway::from_str(
            &std::fs::read_to_string(archive.join(".openspec.yaml")).unwrap(),
        )
        .unwrap();
        assert_eq!(metadata.get("schema").map(String::as_str), Some("custom"));
        assert_eq!(metadata.get("mnemo_plan"), Some(&plan.id));
        assert!(!archive.join("specs").exists());
        assert!(dir.path().join("openspec/specs/importer/spec.md").is_file());
    }

    /// A section body that opens with `# ` / `## ` lines must stay inside its
    /// section (review L3 class, backlog 77ff8f45): board.json keeps the raw
    /// text, the plan render escapes those lines, and the archive therefore
    /// still carries the lead's words without a backslash.
    #[tokio::test]
    async fn a_section_heading_does_not_rename_the_plan() {
        let dir = tempfile::tempdir().unwrap();
        research_schema(dir.path(), true);
        let board = board(dir.path());
        let plan = board
            .create_with_sections(
                PlanDraft {
                    spec_deltas: vec![added_delta("importer", "Preserve source rows")],
                    ..draft("Custom archive")
                },
                research_section("# Findings\n\nInspected src/import.rs."),
            )
            .unwrap();
        board
            .update_with_sections(
                &plan.id,
                PlanEdit::default(),
                Some(research_section(
                    "# Findings\n\nInspected src/import.rs again.",
                )),
            )
            .unwrap();

        let parsed =
            PlanFile::read_from_file(&dir.path().join("plans").join(format!("{}.md", plan.id)))
                .unwrap();
        assert_eq!(parsed.title, "Custom archive");

        complete_steps(&board, &plan.id);
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let archive = archive_dir(dir.path(), &plan.id, "custom-archive");
        let research = std::fs::read_to_string(archive.join("research.md")).unwrap();
        assert_eq!(research, "# Findings\n\nInspected src/import.rs again.\n");
    }

    #[tokio::test]
    async fn a_close_retries_after_the_archive_succeeded_but_the_report_failed() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed(dir.path());
        let board = board(dir.path());
        let plan = board
            .create(PlanDraft {
                spec_deltas: vec![added_delta("importer", "Preserve source rows")],
                ..draft("Archive retry")
            })
            .unwrap();
        complete_steps(&board, &plan.id);

        // A plain file where the reviews directory should be makes the report
        // write fail while the OpenSpec writes before it already succeeded.
        std::fs::write(dir.path().join("reviews"), "not a directory").unwrap();
        let CloseOutcome::Blocked { reasons } =
            board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("a failed report write must block the close");
        };
        assert!(
            reasons
                .iter()
                .any(|reason| reason.contains("could not write the review report")),
            "{reasons:?}"
        );
        assert!(dir
            .path()
            .join("openspec/specs/importer/spec.md")
            .is_file());
        assert_eq!(board.get(&plan.id).unwrap().status, BoardStatus::Open);

        // Repair the reviews directory and retry: the close must not re-apply
        // the already-merged and already-archived spec changes.
        std::fs::remove_file(dir.path().join("reviews")).unwrap();
        std::fs::create_dir(dir.path().join("reviews")).unwrap();
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let spec =
            std::fs::read_to_string(dir.path().join("openspec/specs/importer/spec.md")).unwrap();
        assert_eq!(
            spec.matches("### Requirement: Preserve source rows")
                .count(),
            1,
            "{spec}"
        );
        let archive = dir.path().join("openspec/changes/archive");
        assert_eq!(std::fs::read_dir(&archive).unwrap().count(), 1);
        assert_eq!(board.get(&plan.id).unwrap().status, BoardStatus::Closed);
    }

    #[test]
    fn custom_required_section_shows_guidance_and_recorded_schema_survives_config_changes() {
        let dir = tempfile::tempdir().unwrap();
        research_schema(dir.path(), true);
        let board = board(dir.path());

        let missing = board.create(draft("Missing research")).unwrap_err();
        for expected in [
            "artifact 'research'",
            "# Research",
            "Replace with findings.",
            "Investigate and record evidence.",
            "Cite the inspected files.",
            "sections.research",
        ] {
            assert!(missing.contains(expected), "missing {expected:?}: {missing}");
        }
        let unchanged = board
            .create_with_sections(
                draft("Template research"),
                research_section("# Research\n\nReplace with findings.\n"),
            )
            .unwrap_err();
        assert!(unchanged.contains("still identical to its template"), "{unchanged}");
        assert!(unchanged.contains("Cite the inspected files."), "{unchanged}");

        let plan = board
            .create_with_sections(
                draft("Researched"),
                research_section("Inspected src/import.rs; the parser drops rows."),
            )
            .unwrap();
        assert_eq!(plan.schema, "custom@7");
        assert!(board.dispatch_blockers(&plan.id).unwrap().is_empty());
        let markdown = board.read_markdown(&plan.id).unwrap();
        assert!(markdown.contains("## research\n\nInspected src/import.rs"), "{markdown}");
        let brief = board.brief_for(&plan.id, 1).unwrap();
        assert!(brief.contains("## Project context\n\nProject schema context."), "{brief}");
        assert!(brief.contains("### Artifact: research\nInvestigate and record evidence."));
        assert!(brief.contains("## research\n\nInspected src/import.rs"));

        std::fs::write(
            dir.path().join("openspec/config.yaml"),
            "schema: spec-driven\ncontext: Changed project context.\nrules:\n  research: New rule\n",
        )
        .unwrap();
        let updated = board
            .update(
                &plan.id,
                PlanEdit {
                    progress_note: Some("schema remains pinned".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.schema, "custom@7");
        assert_eq!(updated.sections, plan.sections);
        assert!(board.brief_for(&plan.id, 1).unwrap().contains("Changed project context."));
    }

    #[test]
    fn apply_requires_blocks_dispatch_until_the_section_is_supplied() {
        let dir = tempfile::tempdir().unwrap();
        research_schema(dir.path(), false);
        let board = board(dir.path());
        let plan = board.create(draft("Research before apply")).unwrap();

        let blockers = board.dispatch_blockers(&plan.id).unwrap();
        assert_eq!(blockers.len(), 1, "{blockers:?}");
        assert!(blockers[0].contains("artifact 'research'"));
        assert!(blockers[0].contains("# Research"));
        assert!(blockers[0].contains("Cite the inspected files."));

        let updated = board
            .update_with_sections(
                &plan.id,
                PlanEdit::default(),
                Some(research_section("Evidence: src/import.rs retains every row.")),
            )
            .unwrap();
        assert_eq!(updated.sections["research"], "Evidence: src/import.rs retains every row.");
        assert!(board.dispatch_blockers(&plan.id).unwrap().is_empty());
        assert!(board
            .read_markdown(&plan.id)
            .unwrap()
            .contains("## research\n\nEvidence: src/import.rs retains every row."));
    }

    #[tokio::test]
    async fn external_bug_fixing_close_is_exempt_from_the_learning_gate() {
        use crate::memory::{HashEmbedder, MemoryStore};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let board = board(dir.path()).with_memory(store);
        board.set_external_lead_attached(true);
        let plan = board
            .create(PlanDraft {
                kind: PlanKind::BugFixing,
                bug: Some("rows vanish".to_string()),
                context: format!(
                    "{CONTEXT} Regression test: importer_keeps_rows in tests/import.rs fails without the fix."
                ),
                steps: vec!["Fix src/import.rs".to_string()],
                ..draft("Bug")
            })
            .unwrap();
        board
            .update(
                &plan.id,
                PlanEdit {
                    regression_test: Some("importer_keeps_rows".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        board.tick(&plan.id, 0, "merged").unwrap();
        let CloseOutcome::Closed {
            knowledge_nudge, ..
        } = board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("a bug_fixing plan closes");
        };
        assert!(!knowledge_nudge, "bug_fixing plans are exempt");
    }

    #[test]
    fn capability_names_lists_sorted_folders_and_ignores_files() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());

        // No specs directory yet: no names, not an error.
        assert!(board.capability_names().unwrap().is_empty());

        let specs = dir.path().join("openspec/specs");
        std::fs::create_dir_all(specs.join("tier-ladder")).unwrap();
        std::fs::create_dir_all(specs.join("dispatch-routing")).unwrap();
        std::fs::create_dir_all(specs.join("plan-board")).unwrap();
        std::fs::write(specs.join("README.md"), "not a capability\n").unwrap();

        assert_eq!(
            board.capability_names().unwrap(),
            vec![
                "dispatch-routing".to_string(),
                "plan-board".to_string(),
                "tier-ladder".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn built_in_and_store_less_external_close_skip_the_learning_gate() {
        use crate::memory::{HashEmbedder, MemoryStore};

        let dir = tempfile::tempdir().unwrap();
        let external = board(dir.path());
        external.set_external_lead_attached(true);
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let board = board(dir.path()).with_memory(store);
        let plan = create(&board, "Importer");
        board.tick(&plan.id, 0, "ok").unwrap();
        board.tick(&plan.id, 1, "ok").unwrap();
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed {
                knowledge_nudge: false,
                ..
            }
        ));

        let plan = create(&external, "Store-less external");
        external.tick(&plan.id, 0, "ok").unwrap();
        external.tick(&plan.id, 1, "ok").unwrap();
        assert!(matches!(
            external
                .try_close(&plan.id, &FakeLedger::passing())
                .await,
            CloseOutcome::Closed {
                knowledge_nudge: false,
                ..
            }
        ));
    }

    /// A [`SpecCommitter`] that records calls instead of touching git.
    #[derive(Default)]
    struct RecordingCommitter {
        commits: Mutex<Vec<(Vec<String>, String)>>,
        pending: Mutex<Vec<String>>,
        failures: Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl SpecCommitter for RecordingCommitter {
        async fn commit(
            &self,
            _repo_root: &Path,
            paths: &[String],
            message: &str,
        ) -> Result<String, String> {
            let mut failures = self.failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err("simulated git failure".to_string());
            }
            self.commits
                .lock()
                .unwrap()
                .push((paths.to_vec(), message.to_string()));
            Ok("abc1234".to_string())
        }

        async fn uncommitted(
            &self,
            _repo_root: &Path,
            _prefix: &str,
        ) -> Result<Vec<String>, String> {
            Ok(self.pending.lock().unwrap().clone())
        }
    }

    /// The OpenSpec folder of a checkout laid out like the real one.
    fn repo_openspec(dir: &Path) -> PathBuf {
        dir.join(".coding").join("openspec")
    }

    /// A board over `<repo>/.coding/plans`, so a close's repository root is
    /// `<repo>` exactly as it is in a real checkout.
    fn repo_board(dir: &Path) -> PlanBoard {
        PlanBoard::new(dir.join(".coding").join("plans"), dir.join(".coding").join("reviews"))
    }

    fn repo_archive_dir(dir: &Path, id: &str, title_slug: &str) -> PathBuf {
        repo_openspec(dir)
            .join("changes")
            .join("archive")
            .join(format!("{}-{id}-{title_slug}", today()))
    }

    fn read_spec(dir: &Path, capability: &str) -> String {
        std::fs::read_to_string(
            repo_openspec(dir)
                .join("specs")
                .join(capability)
                .join("spec.md"),
        )
        .unwrap()
    }

    /// Write a capability spec into the checkout's OpenSpec folder.
    fn write_repo_spec(dir: &Path, capability: &str, requirements: &[&str]) -> Spec {
        let folder = repo_openspec(dir).join("specs").join(capability);
        std::fs::create_dir_all(&folder).unwrap();
        let mut spec = Spec::new(capability);
        for name in requirements {
            spec.add_requirement(requirement(name));
        }
        std::fs::write(folder.join("spec.md"), spec.render()).unwrap();
        spec
    }

    /// Declare one governed file per capability, so a delta that creates the
    /// capability passes the new-capability rule.
    fn declare_governed_for(dir: &Path, capabilities: &[&str]) {
        let openspec = repo_openspec(dir);
        std::fs::create_dir_all(&openspec).unwrap();
        let mut text = String::from("governed_files:\n");
        for capability in capabilities {
            text.push_str(&format!("  {capability}:\n    - src/{capability}_core.rs\n"));
        }
        std::fs::write(openspec.join("config.yaml"), text).unwrap();
    }

    /// Every file under the checkout's OpenSpec folder, repo-relative.
    fn repo_files(dir: &Path) -> Vec<String> {
        fn walk(root: &Path, at: &Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(at) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else if let Ok(relative) = path.strip_prefix(root) {
                    out.push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, &repo_openspec(dir), &mut out);
        out.sort();
        out
    }

    #[tokio::test]
    async fn close_commits_specs_and_archive_once() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed_for(dir.path(), &["importer", "exporter"]);
        let committer = Arc::new(RecordingCommitter::default());
        let board = repo_board(dir.path()).with_committer(committer.clone());
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["Both specs gain their requirement in one commit.".to_string()],
                spec_deltas: vec![
                    added_delta("importer", "Rows survive"),
                    added_delta("exporter", "Rows export"),
                ],
                ..draft("Committed close")
            })
            .unwrap();
        complete_steps(&board, &plan.id);
        let CloseOutcome::Closed {
            spec_commit,
            spec_changes,
            ..
        } = board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("the close succeeds");
        };
        assert_eq!(spec_commit.as_deref(), Some("abc1234"));
        let commits = committer.commits.lock().unwrap();
        assert_eq!(commits.len(), 1, "exactly one spec commit");
        let (paths, message) = &commits[0];
        assert!(
            message.starts_with(&format!("spec: close plan {} ", plan.id)),
            "{message}"
        );
        assert!(
            paths.contains(&".coding/openspec/specs/importer/spec.md".to_string()),
            "{paths:?}"
        );
        assert!(
            paths.contains(&".coding/openspec/specs/exporter/spec.md".to_string()),
            "{paths:?}"
        );
        let archive_prefix = format!(".coding/openspec/changes/archive/{}-{}-", today(), plan.id);
        assert!(
            paths.iter().any(|path| path.starts_with(&archive_prefix)),
            "{paths:?}"
        );
        for path in paths {
            assert!(dir.path().join(path).is_file(), "committed path exists: {path}");
            assert!(!path.contains('\\'), "repo paths use '/': {path}");
        }
        assert_eq!(spec_changes.len(), 2, "{spec_changes:?}");
        assert!(
            spec_changes
                .iter()
                .any(|line| line.starts_with("importer: ") && line.contains("Rows survive")),
            "{spec_changes:?}"
        );
    }

    #[tokio::test]
    async fn close_commit_failure_blocks_and_retry_commits() {
        let dir = tempfile::tempdir().unwrap();
        write_repo_spec(dir.path(), "importer", &["Keep me"]);
        declare_governed_for(dir.path(), &["importer"]);
        let committer = Arc::new(RecordingCommitter::default());
        *committer.failures.lock().unwrap() = 1;
        let board = repo_board(dir.path()).with_committer(committer.clone());
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["The merge is committed or the close says why not.".to_string()],
                spec_deltas: vec![added_delta("importer", "Rows survive")],
                ..draft("Commit failure")
            })
            .unwrap();
        complete_steps(&board, &plan.id);
        let CloseOutcome::Blocked { reasons } =
            board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("a failed commit blocks the close");
        };
        assert!(
            reasons[0].contains("could not commit the spec merge"),
            "{reasons:?}"
        );
        assert!(
            reasons[0].contains("openspec/specs/importer/spec.md"),
            "the reason names the written files: {reasons:?}"
        );
        assert_eq!(board.get(&plan.id).unwrap().status, BoardStatus::Open);
        assert_eq!(
            read_spec(dir.path(), "importer")
                .matches("### Requirement: Rows survive")
                .count(),
            1
        );

        // The retry finds the marker, does not re-apply the delta, and commits
        // what the failed attempt left uncommitted.
        *committer.pending.lock().unwrap() = repo_files(dir.path());
        let CloseOutcome::Closed { spec_commit, .. } =
            board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("the retry closes");
        };
        assert_eq!(spec_commit.as_deref(), Some("abc1234"));
        assert_eq!(committer.commits.lock().unwrap().len(), 1);
        let spec = read_spec(dir.path(), "importer");
        assert_eq!(
            spec.matches("### Requirement: Rows survive").count(),
            1,
            "the delta was applied once: {spec}"
        );
        assert_eq!(spec.matches("## History").count(), 1, "{spec}");
    }

    #[tokio::test]
    async fn close_appends_spec_history_line_per_capability() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed_for(dir.path(), &["importer", "exporter"]);
        let board = repo_board(dir.path());
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["Each touched spec records the plan.".to_string()],
                spec_deltas: vec![
                    added_delta("importer", "Rows survive"),
                    added_delta("exporter", "Rows export"),
                ],
                ..draft("History per capability")
            })
            .unwrap();
        complete_steps(&board, &plan.id);
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        for capability in ["importer", "exporter"] {
            let spec = read_spec(dir.path(), capability);
            let last = spec.trim_end().rsplit("\n## ").next().unwrap();
            assert!(last.starts_with("History\n"), "{capability}: {spec}");
            assert!(
                last.contains(&format!("plan {} \"History per capability\"", plan.id)),
                "{capability}: {spec}"
            );
        }
        assert!(read_spec(dir.path(), "importer").contains("Rows survive"));
        assert!(read_spec(dir.path(), "exporter").contains("Rows export"));
    }

    #[tokio::test]
    async fn close_applies_purpose_edit_and_archives_old_body() {
        let dir = tempfile::tempdir().unwrap();
        let folder = repo_openspec(dir.path()).join("specs").join("importer");
        std::fs::create_dir_all(&folder).unwrap();
        let mut spec = Spec::new("importer");
        spec.replace_section("Purpose", "Imports rows.")
            .expect("set the purpose");
        spec.add_requirement(requirement("Keep me"));
        std::fs::write(folder.join("spec.md"), spec.render()).unwrap();
        declare_governed_for(dir.path(), &["importer"]);
        let board = repo_board(dir.path());
        let plan = board
            .create(PlanDraft {
                spec_edits: vec![SpecEdit {
                    capability: "importer".to_string(),
                    section: "Purpose".to_string(),
                    text: "Imports every row, in order.".to_string(),
                    change: "drop the not-yet wording".to_string(),
                }],
                ..draft("Edited purpose")
            })
            .unwrap();
        complete_steps(&board, &plan.id);
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let spec = read_spec(dir.path(), "importer");
        assert!(spec.contains("Imports every row, in order."), "{spec}");
        assert!(!spec.contains("Imports rows."), "{spec}");
        assert!(
            spec.contains(&format!(
                "- {} · plan {} \"Edited purpose\" · Purpose: drop the not-yet wording",
                today(),
                plan.id
            )),
            "{spec}"
        );

        let archive = repo_archive_dir(dir.path(), &plan.id, "edited-purpose");
        let previous =
            std::fs::read_to_string(archive.join("specs/importer/previous.md")).unwrap();
        assert!(previous.contains("## Section: Purpose"), "{previous}");
        assert!(previous.contains("Imports rows."), "{previous}");
        let edits = std::fs::read_to_string(archive.join("specs/importer/edits.md")).unwrap();
        assert!(edits.contains("Imports every row, in order."), "{edits}");
        assert!(edits.contains("drop the not-yet wording"), "{edits}");
    }

    #[tokio::test]
    async fn close_with_only_edits_archives_and_commits() {
        let dir = tempfile::tempdir().unwrap();
        let folder = repo_openspec(dir.path()).join("specs").join("importer");
        std::fs::create_dir_all(&folder).unwrap();
        let mut spec = Spec::new("importer");
        spec.replace_section("Purpose", "Imports rows.")
            .expect("set the purpose");
        std::fs::write(folder.join("spec.md"), spec.render()).unwrap();
        declare_governed_for(dir.path(), &["importer"]);
        let committer = Arc::new(RecordingCommitter::default());
        let board = repo_board(dir.path()).with_committer(committer.clone());
        let plan = board
            .create(PlanDraft {
                spec_edits: vec![SpecEdit {
                    capability: "importer".to_string(),
                    section: "Purpose".to_string(),
                    text: "Imports every row.".to_string(),
                    change: "purpose is current".to_string(),
                }],
                ..draft("Edit only close")
            })
            .unwrap();
        complete_steps(&board, &plan.id);
        let CloseOutcome::Closed {
            spec_commit,
            spec_changes,
            ..
        } = board.try_close(&plan.id, &FakeLedger::passing()).await
        else {
            panic!("a plan with only prose edits closes");
        };
        assert_eq!(spec_commit.as_deref(), Some("abc1234"));
        assert_eq!(committer.commits.lock().unwrap().len(), 1);
        assert_eq!(spec_changes.len(), 1, "{spec_changes:?}");
        assert!(spec_changes[0].starts_with("importer: "), "{spec_changes:?}");
        assert!(
            spec_changes[0].contains("Purpose: purpose is current"),
            "{spec_changes:?}"
        );

        let archive = repo_archive_dir(dir.path(), &plan.id, "edit-only-close");
        assert!(archive.join(".openspec.yaml").is_file(), "the marker exists");
        assert!(archive.join("specs/importer/edits.md").is_file());
        assert!(archive.join("specs/importer/previous.md").is_file());
        let spec = read_spec(dir.path(), "importer");
        assert!(spec.contains("Imports every row."), "{spec}");
        assert!(
            spec.contains(&format!("plan {} \"Edit only close\"", plan.id)),
            "{spec}"
        );
    }

    #[tokio::test]
    async fn revised_requirement_needs_revised_because() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed_for(dir.path(), &["importer"]);
        let board = repo_board(dir.path());
        let plan = board
            .create(PlanDraft {
                spec_deltas: vec![added_delta("importer", "Rows survive")],
                ..draft("Revision gate")
            })
            .unwrap();
        let mut revision = Delta {
            capability: "importer".to_string(),
            ..Delta::default()
        };
        revision.modified.push(requirement("Rows survive"));

        let error = board
            .update(
                &plan.id,
                PlanEdit {
                    spec_deltas: vec![revision.clone()],
                    ..PlanEdit::default()
                },
            )
            .unwrap_err();
        assert!(error.contains("'Rows survive' of 'importer'"), "{error}");
        assert!(error.contains("revised_because"), "{error}");

        revision.modified[0].revised_because = "too short".to_string();
        let error = board
            .update(
                &plan.id,
                PlanEdit {
                    spec_deltas: vec![revision.clone()],
                    ..PlanEdit::default()
                },
            )
            .unwrap_err();
        assert!(error.contains("revised_because"), "{error}");

        revision.modified[0].revised_because =
            "the earlier rule lost rows on re-import".to_string();
        board
            .update(
                &plan.id,
                PlanEdit {
                    spec_deltas: vec![revision],
                    ..PlanEdit::default()
                },
            )
            .unwrap();
    }

    #[tokio::test]
    async fn added_revision_of_a_plan_added_requirement_supersedes_it() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed_for(dir.path(), &["importer"]);
        let board = repo_board(dir.path());
        let mut first = added_delta("importer", "Rows survive");
        first.added[0].text = "The system SHALL keep every imported row.".to_string();
        first.added[0].change = "keep rows".to_string();
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["Every imported row is kept.".to_string()],
                spec_deltas: vec![first],
                ..draft("Revision sent as added")
            })
            .unwrap();
        let mut revision = Delta {
            capability: "importer".to_string(),
            ..Delta::default()
        };
        let mut changed = requirement("Rows survive");
        changed.text = "The system SHALL keep every row and its order.".to_string();
        changed.change = "keep rows and order".to_string();
        changed.revised_because = "the earlier rule lost the row order".to_string();
        revision.added.push(changed);
        board
            .update(
                &plan.id,
                PlanEdit {
                    spec_deltas: vec![revision],
                    ..PlanEdit::default()
                },
            )
            .unwrap();
        complete_steps(&board, &plan.id);
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let spec = read_spec(dir.path(), "importer");
        assert!(spec.contains("keep every row and its order"), "{spec}");
        assert_eq!(
            spec.matches("Superseded during plan").count(),
            1,
            "one superseded version: {spec}"
        );
        assert!(
            spec.contains(&format!(
                "Superseded during plan {}: \"The system SHALL keep every imported row.\" — \
                 rejected because the earlier rule lost the row order",
                plan.id
            )),
            "{spec}"
        );
        let history: Vec<&str> = spec
            .lines()
            .filter(|line| line.contains(&format!("· added · plan {} ", plan.id)))
            .collect();
        assert_eq!(history.len(), 1, "one History line for the plan: {spec}");
        assert!(
            history[0].contains("(revised during plan) · [change]("),
            "{spec}"
        );
    }

    #[tokio::test]
    async fn added_revision_without_a_reason_names_revised_because() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed_for(dir.path(), &["importer"]);
        let board = repo_board(dir.path());
        let plan = board
            .create(PlanDraft {
                spec_deltas: vec![added_delta("importer", "Rows survive")],
                ..draft("Revision without a reason")
            })
            .unwrap();
        let mut revision = Delta {
            capability: "importer".to_string(),
            ..Delta::default()
        };
        revision.added.push(requirement("Rows survive"));
        let error = board
            .update(
                &plan.id,
                PlanEdit {
                    spec_deltas: vec![revision],
                    ..PlanEdit::default()
                },
            )
            .unwrap_err();
        assert!(error.contains("revised_because"), "{error}");
        assert!(!error.contains("already exists"), "{error}");
    }

    #[tokio::test]
    async fn adding_a_requirement_the_spec_already_has_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        write_repo_spec(dir.path(), "importer", &["Rows survive"]);
        declare_governed_for(dir.path(), &["importer"]);
        let board = repo_board(dir.path());
        let plan = board.create(draft("Requirement the spec has")).unwrap();
        let error = board
            .update(
                &plan.id,
                PlanEdit {
                    spec_deltas: vec![added_delta("importer", "Rows survive")],
                    ..PlanEdit::default()
                },
            )
            .unwrap_err();
        assert!(error.contains("already exists"), "{error}");
    }

    #[tokio::test]
    async fn revised_requirement_closes_with_superseded_decisions_and_one_history_line() {
        let dir = tempfile::tempdir().unwrap();
        declare_governed_for(dir.path(), &["importer"]);
        let board = repo_board(dir.path());
        let mut first = added_delta("importer", "Turret aggro");
        first.added[0].text = "The system SHALL target the engineer first.".to_string();
        first.added[0].change = "engineer first".to_string();
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["The shipped rule is the damage-weighted one.".to_string()],
                spec_deltas: vec![first],
                ..draft("Turret aggro")
            })
            .unwrap();
        for (text, reason, change) in [
            (
                "The system SHALL target the most damage dealt.",
                "engineers had no target",
                "most damage",
            ),
            (
                "The system SHALL pick a target by damage-weighted chance per kind.",
                "one target starved the swarm",
                "damage weighted",
            ),
        ] {
            let mut revision = Delta {
                capability: "importer".to_string(),
                ..Delta::default()
            };
            let mut changed = requirement("Turret aggro");
            changed.text = text.to_string();
            changed.change = change.to_string();
            changed.revised_because = reason.to_string();
            revision.modified.push(changed);
            board
                .update(
                    &plan.id,
                    PlanEdit {
                        spec_deltas: vec![revision],
                        ..PlanEdit::default()
                    },
                )
                .unwrap();
        }
        complete_steps(&board, &plan.id);
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let spec = read_spec(dir.path(), "importer");
        assert!(spec.contains("damage-weighted chance per kind"), "{spec}");
        assert!(
            spec.contains(&format!(
                "Superseded during plan {}: \"The system SHALL target the engineer first.\" \
                 — rejected because engineers had no target",
                plan.id
            )),
            "{spec}"
        );
        assert!(
            spec.contains(&format!(
                "Superseded during plan {}: \"The system SHALL target the most damage dealt.\" \
                 — rejected because one target starved the swarm",
                plan.id
            )),
            "{spec}"
        );
        let history: Vec<&str> = spec
            .lines()
            .filter(|line| line.contains(&format!("· added · plan {} ", plan.id)))
            .collect();
        assert_eq!(history.len(), 1, "one History line for the plan: {spec}");
        assert!(
            history[0].contains("(revised during plan) · [change]("),
            "{spec}"
        );
    }

    #[tokio::test]
    async fn spec_edits_persist_in_board_json() {
        let dir = tempfile::tempdir().unwrap();
        let folder = repo_openspec(dir.path()).join("specs").join("importer");
        std::fs::create_dir_all(&folder).unwrap();
        let mut spec = Spec::new("importer");
        spec.replace_section("Purpose", "Imports rows.")
            .expect("set the purpose");
        std::fs::write(folder.join("spec.md"), spec.render()).unwrap();
        declare_governed_for(dir.path(), &["importer"]);
        let board = repo_board(dir.path());
        let plan = board
            .create(PlanDraft {
                spec_edits: vec![SpecEdit {
                    capability: "importer".to_string(),
                    section: "Purpose".to_string(),
                    text: "Imports every row.".to_string(),
                    change: "purpose is current".to_string(),
                }],
                ..draft("Persisted edits")
            })
            .unwrap();
        let board_json = dir.path().join(".coding").join("plans").join("board.json");
        let raw = std::fs::read_to_string(&board_json).unwrap();
        assert!(raw.contains("spec_edits"), "{raw}");
        assert!(raw.contains("purpose is current"), "{raw}");

        board
            .update(
                &plan.id,
                PlanEdit {
                    spec_edits: vec![SpecEdit {
                        capability: "importer".to_string(),
                        section: "Open questions".to_string(),
                        text: "- None.".to_string(),
                        change: "questions answered".to_string(),
                    }],
                    ..PlanEdit::default()
                },
            )
            .unwrap();
        let stored = board.get(&plan.id).unwrap();
        assert_eq!(stored.spec_edits.len(), 2, "{:?}", stored.spec_edits);
        let raw = std::fs::read_to_string(&board_json).unwrap();
        assert!(raw.contains("questions answered"), "{raw}");
    }

    #[tokio::test]
    async fn spec_edit_on_requirements_section_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        write_repo_spec(dir.path(), "importer", &["Keep me"]);
        declare_governed_for(dir.path(), &["importer"]);
        let board = repo_board(dir.path());
        let error = board
            .create(PlanDraft {
                spec_edits: vec![SpecEdit {
                    capability: "importer".to_string(),
                    section: "Requirements".to_string(),
                    text: "Rewritten".to_string(),
                    change: "wrong path".to_string(),
                }],
                ..draft("Forbidden section")
            })
            .unwrap_err();
        assert!(error.contains("'importer'"), "{error}");
        assert!(error.contains("'Requirements'"), "{error}");

        // A case-only mismatch is refused naming the spec's own title.
        let error = board
            .create(PlanDraft {
                spec_edits: vec![SpecEdit {
                    capability: "importer".to_string(),
                    section: "purpose".to_string(),
                    text: "Rewritten".to_string(),
                    change: "wrong case".to_string(),
                }],
                ..draft("Wrong case")
            })
            .unwrap_err();
        assert!(error.contains("'Purpose'"), "{error}");

        // An empty section body is refused too.
        let error = board
            .create(PlanDraft {
                spec_edits: vec![SpecEdit {
                    capability: "importer".to_string(),
                    section: "Purpose".to_string(),
                    text: "   ".to_string(),
                    change: "empty body".to_string(),
                }],
                ..draft("Empty body")
            })
            .unwrap_err();
        assert!(error.contains("needs the section's new text"), "{error}");
    }

    mod step6_tests {
        use super::*;

        /// A checkout whose `creatures` capability governs the whole creature
        /// folder through a directory glob.
        fn glob_governed_repo(dir: &Path) {
            write_repo_spec(dir, "creatures", &["Dens spawn"]);
            let openspec = repo_openspec(dir);
            std::fs::create_dir_all(&openspec).unwrap();
            std::fs::write(
                openspec.join("config.yaml"),
                "governed_files:\n  creatures:\n    - crates/fg_sim/src/world/creatures/**\n",
            )
            .unwrap();
        }

        /// A one-step draft that edits a file below the creature folder.
        fn dens_draft() -> PlanDraft {
            PlanDraft {
                title: "Den spawning".to_string(),
                goal: "Spawn dens".to_string(),
                context: CONTEXT.to_string(),
                steps: vec![
                    "**Spawn dens** — edit crates/fg_sim/src/world/creatures/dens.rs and add a \
                     test named dens_spawn_in_noise_troughs"
                        .to_string(),
                ],
                ..Default::default()
            }
        }

        #[test]
        fn governed_glob_triggers_spec_impact_gate() {
            let dir = tempfile::tempdir().unwrap();
            glob_governed_repo(dir.path());
            let board = repo_board(dir.path());

            // `crates/fg_sim/src/world/creatures/**` owns dens.rs, so a step
            // touching it needs a creatures delta.
            let error = board.create(dens_draft()).unwrap_err();
            assert!(error.contains("spec impact not covered"), "{error}");
            assert!(
                error.contains("crates/fg_sim/src/world/creatures/dens.rs"),
                "{error}"
            );
            assert!(error.contains("creatures"), "{error}");

            // A delta for the owning capability satisfies the gate.
            board
                .create(PlanDraft {
                    spec_deltas: vec![added_delta("creatures", "Den spawn rule")],
                    ..dens_draft()
                })
                .unwrap();
        }
    }

    mod step7_tests {
        use super::*;
        use async_trait::async_trait;
        use crate::app::openspec::drift::DriftItem;
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// A scripted drift checker: counts its runs and returns a fixed answer.
        struct CountingDrift {
            calls: AtomicUsize,
            outcome: std::result::Result<Vec<DriftItem>, String>,
        }

        impl CountingDrift {
            fn silent() -> Arc<Self> {
                Arc::new(Self {
                    calls: AtomicUsize::new(0),
                    outcome: Ok(Vec::new()),
                })
            }

            fn failing() -> Arc<Self> {
                Arc::new(Self {
                    calls: AtomicUsize::new(0),
                    outcome: Err("the cheap model is down".to_string()),
                })
            }

            fn calls(&self) -> usize {
                self.calls.load(Ordering::SeqCst)
            }
        }

        #[async_trait]
        impl SpecDriftChecker for CountingDrift {
            async fn check(&self, _input: &DriftInput) -> Result<Vec<DriftItem>, String> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.outcome.clone()
            }
        }

        /// A capability spec whose Purpose carries `purpose`.
        fn spec_with_purpose(dir: &Path, capability: &str, purpose: &str) {
            let folder = repo_openspec(dir).join("specs").join(capability);
            std::fs::create_dir_all(&folder).unwrap();
            let mut spec = Spec::new(capability);
            spec.replace_section("Purpose", purpose)
                .expect("set the purpose");
            std::fs::write(folder.join("spec.md"), spec.render()).unwrap();
            declare_governed_for(dir, &[capability]);
        }

        /// The board for the monsters checkout whose Purpose says the work is
        /// not built yet, and a one-step plan that adds a monsters requirement.
        fn monsters_board(dir: &Path) -> PlanBoard {
            spec_with_purpose(dir, "monsters", "Monsters are not built yet.");
            repo_board(dir)
        }

        fn monsters_plan(board: &PlanBoard) -> BoardPlan {
            let plan = board
                .create(PlanDraft {
                    spec_deltas: vec![added_delta("monsters", "Dens spawn")],
                    steps: vec!["**Spawn dens** — add dens.rs".to_string()],
                    ..draft("Drift gate")
                })
                .unwrap();
            complete_steps(board, &plan.id);
            plan
        }

        #[tokio::test]
        async fn stale_not_built_sentence_blocks_close() {
            let dir = tempfile::tempdir().unwrap();
            let board = monsters_board(dir.path());
            let plan = monsters_plan(&board);
            let CloseOutcome::Blocked { reasons } =
                board.try_close(&plan.id, &FakeLedger::passing()).await
            else {
                panic!("the stale Purpose sentence blocks the close");
            };
            let drift = reasons
                .iter()
                .find(|reason| reason.contains("spec drift d1"))
                .unwrap_or_else(|| panic!("a d1 drift reason: {reasons:?}"));
            assert!(drift.contains("monsters"), "{drift}");
            assert!(drift.contains("stale statement"), "{drift}");
            assert!(drift.contains("Monsters are not built yet."), "{drift}");
            assert!(drift.contains("plan_spec_finding"), "{drift}");
            // Nothing was written and the plan is still open.
            assert_eq!(board.get(&plan.id).unwrap().status, BoardStatus::Open);
            assert!(!repo_openspec(dir.path()).join("changes").exists());
        }

        #[tokio::test]
        async fn fixed_finding_requires_the_excerpt_gone() {
            let dir = tempfile::tempdir().unwrap();
            let board = monsters_board(dir.path());
            let plan = monsters_plan(&board);
            assert!(matches!(
                board.try_close(&plan.id, &FakeLedger::passing()).await,
                CloseOutcome::Blocked { .. }
            ));

            // The quoted sentence is still in the merged spec: a fix is refused.
            let error = board
                .resolve_spec_finding(&plan.id, "d1", FindingStatus::Fixed, "")
                .await
                .unwrap_err();
            assert!(
                error.contains("still appears in monsters's merged spec"),
                "{error}"
            );

            // A Purpose edit through the plan removes it; then the fix is accepted.
            board
                .update(
                    &plan.id,
                    PlanEdit {
                        spec_edits: vec![SpecEdit {
                            capability: "monsters".to_string(),
                            section: "Purpose".to_string(),
                            text: "Monsters spawn in dens.".to_string(),
                            change: "drop the not-built-yet note".to_string(),
                        }],
                        ..PlanEdit::default()
                    },
                )
                .unwrap();
            board
                .resolve_spec_finding(&plan.id, "d1", FindingStatus::Fixed, "")
                .await
                .expect("the excerpt is gone, so the fix is accepted");

            let CloseOutcome::Closed { .. } =
                board.try_close(&plan.id, &FakeLedger::passing()).await
            else {
                panic!("the resolved finding no longer blocks the close");
            };
            let spec = read_spec(dir.path(), "monsters");
            assert!(spec.contains("Monsters spawn in dens."), "{spec}");
            assert!(!spec.contains("not built yet"), "{spec}");
        }

        #[tokio::test]
        async fn waived_finding_needs_reason_and_unblocks() {
            let dir = tempfile::tempdir().unwrap();
            let board = monsters_board(dir.path());
            let plan = monsters_plan(&board);
            assert!(matches!(
                board.try_close(&plan.id, &FakeLedger::passing()).await,
                CloseOutcome::Blocked { .. }
            ));

            let error = board
                .resolve_spec_finding(&plan.id, "d1", FindingStatus::Waived, "too short")
                .await
                .unwrap_err();
            assert!(error.contains("at least 10 characters"), "{error}");

            board
                .resolve_spec_finding(
                    &plan.id,
                    "d1",
                    FindingStatus::Waived,
                    "the roster table belongs to another plan",
                )
                .await
                .expect("a reasoned waiver is accepted");
            let CloseOutcome::Closed { .. } =
                board.try_close(&plan.id, &FakeLedger::passing()).await
            else {
                panic!("the waived finding no longer blocks the close");
            };
            let plan_file = dir
                .path()
                .join(".coding")
                .join("plans")
                .join(format!("{}.md", plan.id));
            let text = std::fs::read_to_string(plan_file).unwrap();
            assert!(
                text.contains("spec drift d1 waived: the roster table belongs to another plan"),
                "{text}"
            );
        }

        #[tokio::test]
        async fn drift_reruns_only_when_deltas_change() {
            let dir = tempfile::tempdir().unwrap();
            spec_with_purpose(dir.path(), "monsters", "Monsters spawn in dens.");
            let checker = CountingDrift::silent();
            let board = repo_board(dir.path()).with_drift_checker(checker.clone());
            let plan = monsters_plan(&board);

            assert!(board.drift_gate(&plan.id).await.unwrap().is_empty());
            assert_eq!(checker.calls(), 1);
            assert!(board.drift_gate(&plan.id).await.unwrap().is_empty());
            assert_eq!(checker.calls(), 1, "an unchanged plan does not re-run the pass");

            board
                .update(
                    &plan.id,
                    PlanEdit {
                        spec_edits: vec![SpecEdit {
                            capability: "monsters".to_string(),
                            section: "Purpose".to_string(),
                            text: "Monsters spawn in dens and caves.".to_string(),
                            change: "say what ships".to_string(),
                        }],
                        ..PlanEdit::default()
                    },
                )
                .unwrap();
            assert!(board.drift_gate(&plan.id).await.unwrap().is_empty());
            assert_eq!(checker.calls(), 2, "a changed plan re-runs the pass");
        }

        #[tokio::test]
        async fn checker_error_does_not_block_close() {
            let dir = tempfile::tempdir().unwrap();
            spec_with_purpose(dir.path(), "monsters", "Monsters spawn in dens.");
            let checker = CountingDrift::failing();
            let board = repo_board(dir.path()).with_drift_checker(checker.clone());
            let plan = monsters_plan(&board);
            let CloseOutcome::Closed { .. } =
                board.try_close(&plan.id, &FakeLedger::passing()).await
            else {
                panic!("a model failure never blocks the close");
            };
            assert!(checker.calls() >= 1, "the checker was asked");
            assert!(read_spec(dir.path(), "monsters").contains("Dens spawn"));
        }

        #[tokio::test]
        async fn findings_persist_in_board_json() {
            let dir = tempfile::tempdir().unwrap();
            let board = monsters_board(dir.path());
            let plan = monsters_plan(&board);
            assert!(matches!(
                board.try_close(&plan.id, &FakeLedger::passing()).await,
                CloseOutcome::Blocked { .. }
            ));
            let raw = std::fs::read_to_string(
                dir.path().join(".coding").join("plans").join("board.json"),
            )
            .unwrap();
            let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
            let entry = json["plans"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["id"] == plan.id)
                .expect("the plan row is persisted");
            assert_eq!(entry["spec_findings"][0]["id"], "d1", "{raw}");
            assert_eq!(entry["spec_findings"][0]["status"], "open", "{raw}");
            assert_eq!(entry["spec_findings"][0]["capability"], "monsters", "{raw}");
            assert!(entry["drift_hash"].is_string(), "{raw}");
        }

        /// A checkout with two governed capabilities whose purposes carry no
        /// stale phrase, so only the model half of the pass has anything to say.
        fn two_specs(dir: &Path) {
            for (capability, purpose) in [
                ("monsters", "Monsters spawn in dens."),
                ("roster", "The roster lists every monster."),
            ] {
                let folder = repo_openspec(dir).join("specs").join(capability);
                std::fs::create_dir_all(&folder).unwrap();
                let mut spec = Spec::new(capability);
                spec.replace_section("Purpose", purpose)
                    .expect("set the purpose");
                std::fs::write(folder.join("spec.md"), spec.render()).unwrap();
            }
            declare_governed_for(dir, &["monsters", "roster"]);
        }

        /// A plan that touches both of those capabilities.
        fn two_spec_plan(board: &PlanBoard) -> BoardPlan {
            board
                .create(PlanDraft {
                    spec_deltas: vec![
                        added_delta("monsters", "Dens spawn"),
                        added_delta("roster", "Roster listing"),
                    ],
                    steps: vec!["**Spawn dens** — add dens.rs".to_string()],
                    ..draft("Drift reuse")
                })
                .unwrap()
        }

        /// A drift checker that logs the capability of every call, fails the
        /// capabilities listed in `failing` (each one once), and raises one
        /// answered-question finding for every capability listed in `flagging`.
        #[derive(Default)]
        struct ScriptedDrift {
            calls: Mutex<Vec<String>>,
            failing: Mutex<Vec<String>>,
            flagging: Vec<String>,
        }

        impl ScriptedDrift {
            fn failing_once(capability: &str) -> Arc<Self> {
                Arc::new(Self {
                    failing: Mutex::new(vec![capability.to_string()]),
                    ..Self::default()
                })
            }

            fn flagging(capability: &str) -> Arc<Self> {
                Arc::new(Self {
                    flagging: vec![capability.to_string()],
                    ..Self::default()
                })
            }

            /// How many times `capability` was checked.
            fn count(&self, capability: &str) -> usize {
                self.calls
                    .lock()
                    .expect("call log lock")
                    .iter()
                    .filter(|called| called.as_str() == capability)
                    .count()
            }
        }

        #[async_trait]
        impl SpecDriftChecker for ScriptedDrift {
            async fn check(&self, input: &DriftInput) -> Result<Vec<DriftItem>, String> {
                self.calls
                    .lock()
                    .expect("call log lock")
                    .push(input.capability.clone());
                let fails = {
                    let mut failing = self.failing.lock().expect("failure list lock");
                    match failing
                        .iter()
                        .position(|capability| *capability == input.capability)
                    {
                        Some(at) => {
                            failing.remove(at);
                            true
                        }
                        None => false,
                    }
                };
                if fails {
                    return Err("the cheap model is down".to_string());
                }
                if self.flagging.contains(&input.capability) {
                    return Ok(vec![DriftItem {
                        kind: DriftKind::AnsweredQuestion,
                        capability: input.capability.clone(),
                        excerpt: "Should monsters hunt in packs?".to_string(),
                        explanation: "the plan answered it".to_string(),
                    }]);
                }
                Ok(Vec::new())
            }
        }

        /// A drift checker that only answers once both of its callers are in
        /// flight: a sequential pass deadlocks on the barrier.
        struct BarrierDrift {
            barrier: Arc<tokio::sync::Barrier>,
        }

        #[async_trait]
        impl SpecDriftChecker for BarrierDrift {
            async fn check(&self, _input: &DriftInput) -> Result<Vec<DriftItem>, String> {
                self.barrier.wait().await;
                Ok(Vec::new())
            }
        }

        #[tokio::test]
        async fn drift_checks_run_concurrently() {
            let dir = tempfile::tempdir().unwrap();
            two_specs(dir.path());
            let board = repo_board(dir.path()).with_drift_checker(Arc::new(BarrierDrift {
                barrier: Arc::new(tokio::sync::Barrier::new(2)),
            }));
            let plan = two_spec_plan(&board);
            let pass = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                board.drift_gate(&plan.id),
            )
            .await;
            let reasons = pass
                .expect("both specs are checked at the same time, not one after the other")
                .expect("the pass runs");
            assert!(reasons.is_empty(), "{reasons:?}");
        }

        #[tokio::test]
        async fn a_retry_rechecks_only_changed_specs() {
            let dir = tempfile::tempdir().unwrap();
            two_specs(dir.path());
            let checker = ScriptedDrift::flagging("monsters");
            let board = repo_board(dir.path()).with_drift_checker(checker.clone());
            let plan = two_spec_plan(&board);
            let first = board.drift_gate(&plan.id).await.unwrap();
            assert!(first.iter().any(|reason| reason.contains("d1")), "{first:?}");
            assert_eq!(checker.count("monsters"), 1);
            assert_eq!(checker.count("roster"), 1, "the first pass checks both");

            // Fixing the finding edits monsters' Purpose, so the plan-wide hash
            // changes and the pass runs again — for monsters only.
            board
                .update(
                    &plan.id,
                    PlanEdit {
                        spec_edits: vec![SpecEdit {
                            capability: "monsters".to_string(),
                            section: "Purpose".to_string(),
                            text: "Monsters hunt in packs.".to_string(),
                            change: "answer the open question".to_string(),
                        }],
                        ..PlanEdit::default()
                    },
                )
                .unwrap();
            let second = board.drift_gate(&plan.id).await.unwrap();
            assert_eq!(
                checker.count("monsters"),
                2,
                "the changed spec is checked again"
            );
            assert_eq!(
                checker.count("roster"),
                1,
                "the unchanged spec is not checked again"
            );
            assert!(
                second.iter().any(|reason| reason.contains("d1")),
                "the open finding still blocks: {second:?}"
            );
        }

        #[tokio::test]
        async fn a_failed_drift_call_is_retried_next_time() {
            let dir = tempfile::tempdir().unwrap();
            two_specs(dir.path());
            let checker = ScriptedDrift::failing_once("roster");
            let board = repo_board(dir.path()).with_drift_checker(checker.clone());
            let plan = two_spec_plan(&board);
            assert!(board.drift_gate(&plan.id).await.unwrap().is_empty());
            assert_eq!(checker.count("roster"), 1);
            assert_eq!(checker.count("monsters"), 1);

            // Nothing about the plan changed, and yet the spec whose check failed
            // is checked again while the completed one is reused.
            assert!(board.drift_gate(&plan.id).await.unwrap().is_empty());
            assert_eq!(checker.count("roster"), 2, "the failed check runs again");
            assert_eq!(
                checker.count("monsters"),
                1,
                "the completed check is reused"
            );
        }

        /// The persisted board row of `id`, as board.json carries it.
        fn board_row(dir: &Path, id: &str) -> serde_json::Value {
            let raw = std::fs::read_to_string(dir.join(".coding").join("plans").join("board.json"))
                .expect("board.json");
            let json: serde_json::Value = serde_json::from_str(&raw).expect("parse board.json");
            json["plans"]
                .as_array()
                .expect("plans array")
                .iter()
                .find(|entry| entry["id"] == id)
                .cloned()
                .unwrap_or_else(|| panic!("the plan row is persisted: {raw}"))
        }

        #[tokio::test]
        async fn drift_preview_persists_nothing_and_the_close_still_gates() {
            let dir = tempfile::tempdir().unwrap();
            two_specs(dir.path());
            let checker = ScriptedDrift::flagging("monsters");
            let board = repo_board(dir.path()).with_drift_checker(checker.clone());
            let plan = two_spec_plan(&board);
            complete_steps(&board, &plan.id);

            let preview = board.drift_preview(&plan.id).await;
            assert_eq!(preview.len(), 1, "{preview:?}");
            assert!(
                preview[0].starts_with(
                    "monsters (answered question): \"Should monsters hunt in packs?\""
                ),
                "{preview:?}"
            );
            assert!(preview[0].ends_with("— the plan answered it"), "{preview:?}");
            assert_eq!(checker.count("monsters"), 1);
            assert_eq!(
                checker.count("roster"),
                1,
                "the preview checks every touched spec"
            );

            // Nothing was persisted: no finding, no per-spec hash, no plan hash.
            let row = board_row(dir.path(), &plan.id);
            assert!(row.get("spec_findings").is_none(), "{row}");
            assert!(row.get("drift_hash").is_none(), "{row}");
            assert!(row.get("drift_checked").is_none(), "{row}");

            // The close runs the pass itself and still blocks on the same item.
            let CloseOutcome::Blocked { reasons } =
                board.try_close(&plan.id, &FakeLedger::passing()).await
            else {
                panic!("the close still gates on the drifted spec");
            };
            assert!(
                reasons.iter().any(|reason| reason.contains("spec drift d1")),
                "{reasons:?}"
            );
            let row = board_row(dir.path(), &plan.id);
            assert_eq!(row["spec_findings"][0]["id"], "d1", "{row}");
            assert_eq!(row["spec_findings"][0]["status"], "open", "{row}");
        }

        /// A drift checker slower than any short limit a test injects.
        struct SlowDrift;

        #[async_trait]
        impl SpecDriftChecker for SlowDrift {
            async fn check(&self, _input: &DriftInput) -> Result<Vec<DriftItem>, String> {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                Ok(Vec::new())
            }
        }

        #[tokio::test]
        async fn a_slow_preview_names_the_unfinished_spec() {
            let dir = tempfile::tempdir().unwrap();
            two_specs(dir.path());
            let board = repo_board(dir.path()).with_drift_checker(Arc::new(SlowDrift));
            let plan = two_spec_plan(&board);
            let preview = board
                .drift_preview_with_timeout(&plan.id, std::time::Duration::from_millis(10))
                .await;
            assert_eq!(preview.len(), 2, "{preview:?}");
            for capability in ["monsters", "roster"] {
                let line = preview
                    .iter()
                    .find(|line| line.starts_with(&format!("{capability}:")))
                    .unwrap_or_else(|| panic!("a line for {capability}: {preview:?}"));
                assert!(
                    line.ends_with("the check did not finish in time; the close re-checks it"),
                    "{line}"
                );
            }
            // The preview remembered nothing, so the close checks both again.
            let row = board_row(dir.path(), &plan.id);
            assert!(row.get("drift_hash").is_none(), "{row}");
        }

        /// A notice sink that records every notice it is sent.
        #[derive(Default)]
        struct RecordingNotices {
            sent: Mutex<Vec<(String, String)>>,
        }

        impl RecordingNotices {
            fn sent(&self) -> Vec<(String, String)> {
                self.sent.lock().expect("notice log lock").clone()
            }
        }

        #[async_trait]
        impl DriftNoticeSink for RecordingNotices {
            async fn notice(&self, key: String, text: String) {
                self.sent.lock().expect("notice log lock").push((key, text));
            }
        }

        /// Poll `ready` until it holds, yielding to the background preview
        /// task in between. Bounded by a timeout, never a fixed sleep.
        async fn eventually_within(what: &str, mut ready: impl FnMut() -> bool) {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !ready() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        }

        /// Wait until every background preview task has ended: a running task
        /// holds its own handle to the board.
        async fn previews_ended(board: &Arc<PlanBoard>) {
            eventually_within("the background previews to end", || {
                Arc::strong_count(board) == 1
            })
            .await;
        }

        #[tokio::test]
        async fn a_background_preview_notices_its_findings_once() {
            let dir = tempfile::tempdir().unwrap();
            two_specs(dir.path());
            let checker = ScriptedDrift::flagging("monsters");
            let sink = Arc::new(RecordingNotices::default());
            let board = Arc::new(
                repo_board(dir.path())
                    .with_drift_checker(checker.clone())
                    .with_drift_notice(sink.clone()),
            );
            let plan = two_spec_plan(&board);

            assert!(board.start_drift_preview(&plan.id), "a sink is wired");
            eventually_within("the preview notice", || !sink.sent().is_empty()).await;
            previews_ended(&board).await;

            let sent = sink.sent();
            assert_eq!(sent.len(), 1, "one notice per preview run: {sent:?}");
            let (key, text) = &sent[0];
            assert_eq!(key, &format!("spec-drift-preview:{}:1", plan.id));
            assert!(text.contains("Should monsters hunt in packs?"), "{text}");
            assert!(text.contains("item(s)"), "{text}");
            assert_eq!(
                text,
                &format!(
                    "Spec drift preview for plan {} (advisory; the close gate blocks on these): \
                     1 item(s)\n- monsters (answered question): \"Should monsters hunt in \
                     packs?\" — the plan answered it\nFix them with plan_update spec_edits or a \
                     modified requirement; the close checks again.",
                    plan.id
                )
            );
            assert_eq!(checker.count("monsters"), 1);
            assert_eq!(checker.count("roster"), 1, "every touched spec is checked");

            // Like the synchronous preview it persists nothing.
            let row = board_row(dir.path(), &plan.id);
            assert!(row.get("spec_findings").is_none(), "{row}");
            assert!(row.get("drift_hash").is_none(), "{row}");
            assert!(row.get("drift_checked").is_none(), "{row}");
        }

        /// A drift checker that holds every call until the test lets it go,
        /// and counts the calls that have started.
        struct GatedDrift {
            entered: AtomicUsize,
            gate: tokio::sync::Semaphore,
        }

        #[async_trait]
        impl SpecDriftChecker for GatedDrift {
            async fn check(&self, input: &DriftInput) -> Result<Vec<DriftItem>, String> {
                self.entered.fetch_add(1, Ordering::SeqCst);
                self.gate
                    .acquire()
                    .await
                    .expect("the gate stays open")
                    .forget();
                Ok(vec![DriftItem {
                    kind: DriftKind::AnsweredQuestion,
                    capability: input.capability.clone(),
                    excerpt: "Should monsters hunt in packs?".to_string(),
                    explanation: "the plan answered it".to_string(),
                }])
            }
        }

        #[tokio::test]
        async fn a_newer_preview_supersedes_an_older_one() {
            let dir = tempfile::tempdir().unwrap();
            two_specs(dir.path());
            let checker = Arc::new(GatedDrift {
                entered: AtomicUsize::new(0),
                gate: tokio::sync::Semaphore::new(0),
            });
            let sink = Arc::new(RecordingNotices::default());
            let board = Arc::new(
                repo_board(dir.path())
                    .with_drift_checker(checker.clone())
                    .with_drift_notice(sink.clone()),
            );
            let plan = two_spec_plan(&board);

            // The first preview is still checking (both specs are in flight,
            // held at the gate) when the second one starts.
            assert!(board.start_drift_preview(&plan.id));
            eventually_within("the first preview to be checking", || {
                checker.entered.load(Ordering::SeqCst) == 2
            })
            .await;
            assert!(board.start_drift_preview(&plan.id));
            eventually_within("the second preview to be checking", || {
                checker.entered.load(Ordering::SeqCst) == 4
            })
            .await;
            assert!(sink.sent().is_empty(), "nothing finished while gated");

            // Release both: both finish, and only the newer one delivers.
            checker.gate.add_permits(4);
            eventually_within("the newer preview's notice", || !sink.sent().is_empty()).await;
            previews_ended(&board).await;
            let sent = sink.sent();
            assert_eq!(sent.len(), 1, "only the newer preview delivers: {sent:?}");
            assert_eq!(sent[0].0, format!("spec-drift-preview:{}:2", plan.id));
        }

        #[tokio::test]
        async fn a_clean_preview_sends_no_notice() {
            let dir = tempfile::tempdir().unwrap();
            two_specs(dir.path());
            let checker = CountingDrift::silent();
            let sink = Arc::new(RecordingNotices::default());
            let board = Arc::new(
                repo_board(dir.path())
                    .with_drift_checker(checker.clone())
                    .with_drift_notice(sink.clone()),
            );
            let plan = two_spec_plan(&board);

            assert!(board.start_drift_preview(&plan.id));
            previews_ended(&board).await;
            assert_eq!(checker.calls(), 2, "the preview did check both specs");
            assert!(
                sink.sent().is_empty(),
                "silence means nothing was found: {:?}",
                sink.sent()
            );
        }

        #[tokio::test]
        async fn without_a_sink_no_background_preview_starts() {
            let dir = tempfile::tempdir().unwrap();
            two_specs(dir.path());
            let checker = CountingDrift::silent();
            let board = Arc::new(repo_board(dir.path()).with_drift_checker(checker.clone()));
            let plan = two_spec_plan(&board);

            assert!(!board.start_drift_preview(&plan.id));
            previews_ended(&board).await;
            assert_eq!(checker.calls(), 0, "nothing ran in the background");
            // The synchronous preview is still there for the plan tools.
            assert!(board.drift_preview(&plan.id).await.is_empty());
            assert_eq!(checker.calls(), 2);
        }
    }

    /// Step 8 of plan 95b64c9b: the merge-gate bookkeeping a plan carries.
    mod step8_tests {
        use super::*;

        #[test]
        fn declared_spec_edits_survive_plan_update() {
            let dir = tempfile::tempdir().expect("dir");
            let board = board(dir.path());
            let plan = create(&board, "Declared edits");
            assert_eq!(board.no_spec_impact(&plan.id).expect("read"), None);
            board
                .record_declared_spec_edit(&plan.id, 2, "monsters", "roster table updated")
                .expect("record the declaration");
            // A later plan_update reloads the entry and must not drop the
            // declaration the merge gate recorded.
            board
                .update(
                    &plan.id,
                    PlanEdit {
                        decision: Some("keep the roster table".to_string()),
                        ..PlanEdit::default()
                    },
                )
                .expect("update the plan");
            let board_json =
                std::fs::read_to_string(dir.path().join("plans").join("board.json"))
                    .expect("board.json");
            assert!(board_json.contains("roster table updated"), "{board_json}");
            assert!(board_json.contains("\"monsters\""), "{board_json}");
            // The declaration is idempotent: a retried merge records it once.
            board
                .record_declared_spec_edit(&plan.id, 2, "monsters", "roster table updated")
                .expect("record the declaration again");
            let board_json =
                std::fs::read_to_string(dir.path().join("plans").join("board.json"))
                    .expect("board.json");
            assert_eq!(
                board_json.matches("roster table updated").count(),
                1,
                "{board_json}"
            );
        }
    }

    #[tokio::test]
    async fn backfill_writes_history_archive_and_commit() {
        let dir = tempfile::tempdir().unwrap();
        write_repo_spec(dir.path(), "importer", &["Keep me"]);
        let committer = Arc::new(RecordingCommitter::default());
        let board = repo_board(dir.path()).with_committer(committer.clone());
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["A closed plan's spec trail can be recorded later.".to_string()],
                no_spec_impact: Some("the importer spec already covers the fix".to_string()),
                ..draft("Stale spec")
            })
            .unwrap();
        complete_steps(&board, &plan.id);
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let ledger = FakeLedger {
            merges: vec!["abc1234def5678".to_string()],
            ..FakeLedger::passing()
        };
        let outcome = board
            .backfill_spec(
                &plan.id,
                vec![added_delta("importer", "Rows survive")],
                Vec::new(),
                &ledger,
            )
            .await
            .expect("the backfill succeeds");
        let spec = read_spec(dir.path(), "importer");
        assert!(
            spec.contains(&format!("backfilled {}; merged in abc1234", today())),
            "{spec}"
        );
        assert!(spec.contains(&format!("plan {}", plan.id)), "{spec}");
        assert!(
            spec.contains(&format!("plan {}", plan.id)),
            "the spec-level History names the plan: {spec}"
        );
        assert!(
            outcome.archive_dir.ends_with("-backfill"),
            "{}",
            outcome.archive_dir
        );
        let marker =
            std::fs::read_to_string(dir.path().join(&outcome.archive_dir).join(".openspec.yaml"))
                .expect("the backfill marker");
        assert!(marker.contains("backfilled:"), "{marker}");
        assert!(marker.contains("abc1234def5678"), "{marker}");
        assert!(
            !archive::already_archived(&repo_openspec(dir.path()), &plan.id),
            "a backfill marker must not satisfy the close's already-archived check"
        );
        assert_eq!(outcome.spec_commit.as_deref(), Some("abc1234"));
        let commits = committer.commits.lock().unwrap();
        assert_eq!(commits.len(), 1, "exactly one backfill commit");
        let (paths, message) = &commits[0];
        assert_eq!(
            message,
            &format!("spec: backfill plan {} {}", plan.id, plan.title)
        );
        assert!(
            paths.contains(&".coding/openspec/specs/importer/spec.md".to_string()),
            "{paths:?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with(".openspec.yaml")),
            "{paths:?}"
        );
    }

    #[tokio::test]
    async fn backfill_refuses_open_plan() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Still open");
        let error = board
            .backfill_spec(
                &plan.id,
                vec![added_delta("importer", "Rows survive")],
                Vec::new(),
                &FakeLedger::passing(),
            )
            .await
            .expect_err("an open plan is refused");
        assert!(error.contains("is open"), "{error}");
        assert!(error.contains("plan_update"), "{error}");
    }

    #[tokio::test]
    async fn backfill_report_lists_closed_plan_without_history_and_clears_after_backfill() {
        let dir = tempfile::tempdir().unwrap();
        write_repo_spec(dir.path(), "importer", &["Keep me"]);
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src").join("import.rs"), "fn main() {}\n").unwrap();
        let board = repo_board(dir.path());
        let plan = create(&board, "Stale spec");
        complete_steps(&board, &plan.id);
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        // The capability map is recorded late, exactly as a project learns its
        // own ownership after the fact.
        std::fs::write(
            repo_openspec(dir.path()).join("config.yaml"),
            "governed_files:\n  importer:\n    - src/import.rs\n",
        )
        .unwrap();
        let report = board.hygiene().await.expect("hygiene");
        assert_eq!(report.needs_backfill.len(), 1, "{report:?}");
        let (plan_id, title, capability, files) = &report.needs_backfill[0];
        assert_eq!(plan_id, &plan.id);
        assert_eq!(title, "Stale spec");
        assert_eq!(capability, "importer");
        assert_eq!(files, &vec!["src/import.rs".to_string()]);
        assert!(
            report.render().contains("plan_backfill_spec"),
            "{}",
            report.render()
        );
        assert_eq!(
            report.summary_line().as_deref(),
            Some("plans needing backfill 1")
        );
        board
            .backfill_spec(
                &plan.id,
                vec![added_delta("importer", "Rows survive")],
                Vec::new(),
                &FakeLedger::passing(),
            )
            .await
            .expect("the backfill succeeds");
        let report = board.hygiene().await.expect("hygiene");
        assert!(report.needs_backfill.is_empty(), "{report:?}");
        assert_eq!(report.summary_line(), None);
    }

    #[test]
    fn hygiene_summary_counts_each_kind() {
        let mut report = HygieneReport::default();
        assert_eq!(report.summary_line(), None);
        assert!(report.is_clean());
        assert!(report.render().contains("clean"));
        report.ownership.unowned.push("crates/a/src/x.rs".to_string());
        report
            .uncommitted_spec_files
            .push(".coding/openspec/specs/a/spec.md".to_string());
        report
            .open_drift
            .push(("p1".to_string(), "d1".to_string(), "not built yet".to_string()));
        report.needs_backfill.push((
            "p2".to_string(),
            "Old plan".to_string(),
            "a".to_string(),
            vec!["crates/a/src/y.rs".to_string()],
        ));
        assert_eq!(
            report.summary_line().as_deref(),
            Some(
                "unowned 1 · uncommitted spec files 1 · open drift findings 1 · plans needing \
                 backfill 1"
            )
        );
        let text = report.render();
        assert!(text.contains("config.yaml"), "{text}");
        assert!(text.contains("plan_spec_finding"), "{text}");
        assert!(text.contains("plan_backfill_spec"), "{text}");
        assert!(text.contains("crates/a/src/x.rs"), "{text}");
    }

    #[tokio::test]
    async fn backfill_refuses_edit_of_requirements_section() {
        let dir = tempfile::tempdir().unwrap();
        write_repo_spec(dir.path(), "importer", &["Keep me"]);
        let board = repo_board(dir.path());
        let plan = board
            .create(PlanDraft {
                acceptance: vec!["A closed plan's spec trail can be recorded later.".to_string()],
                no_spec_impact: Some("the importer spec already covers the fix".to_string()),
                ..draft("Stale spec")
            })
            .unwrap();
        complete_steps(&board, &plan.id);
        assert!(matches!(
            board.try_close(&plan.id, &FakeLedger::passing()).await,
            CloseOutcome::Closed { .. }
        ));
        let edit = SpecEdit {
            capability: "importer".to_string(),
            section: "Requirements".to_string(),
            text: "## Requirements\n\n### Requirement: everything\n".to_string(),
            change: "rewrite the requirements by hand".to_string(),
        };
        let error = board
            .backfill_spec(&plan.id, Vec::new(), vec![edit], &FakeLedger::passing())
            .await
            .expect_err("a backfill may not rewrite the Requirements section");
        assert!(error.contains("importer"), "{error}");
        assert!(error.contains("Requirements"), "{error}");
        assert!(error.contains("not by a section edit"), "{error}");
        assert!(
            !repo_openspec(dir.path())
                .join("changes")
                .join("archive")
                .exists(),
            "a refused backfill writes nothing under changes/archive"
        );
    }

    mod step14_tests {
        use super::*;
        use async_trait::async_trait;

        /// A [`SpecCommitter`] whose first-commit time the test sets, as git's
        /// history would answer it (decision D11).
        struct FirstCommitCommitter {
            first_commit_ms: Mutex<Option<u64>>,
        }

        impl FirstCommitCommitter {
            /// A committer whose history is unknown until the test says.
            fn new(first_commit_ms: Option<u64>) -> Self {
                Self {
                    first_commit_ms: Mutex::new(first_commit_ms),
                }
            }

            /// When the test pretends the capability's `spec.md` appeared.
            fn set(&self, first_commit_ms: Option<u64>) {
                *self.first_commit_ms.lock().unwrap() = first_commit_ms;
            }
        }

        #[async_trait]
        impl SpecCommitter for FirstCommitCommitter {
            async fn commit(
                &self,
                _repo_root: &Path,
                _paths: &[String],
                _message: &str,
            ) -> Result<String, String> {
                Ok("abc1234".to_string())
            }

            async fn uncommitted(
                &self,
                _repo_root: &Path,
                _prefix: &str,
            ) -> Result<Vec<String>, String> {
                Ok(Vec::new())
            }

            async fn first_commit_ms(
                &self,
                _repo_root: &Path,
                _path: &str,
            ) -> Result<Option<u64>, String> {
                Ok(*self.first_commit_ms.lock().unwrap())
            }
        }

        /// A closed plan that touched an owned file and never entered its
        /// capability's spec: the debt the report measures.
        #[tokio::test]
        async fn backfill_report_skips_plans_closed_before_the_spec_was_first_committed() {
            let dir = tempfile::tempdir().unwrap();
            write_repo_spec(dir.path(), "importer", &["Keep me"]);
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::write(dir.path().join("src").join("import.rs"), "fn main() {}\n").unwrap();
            let committer = Arc::new(FirstCommitCommitter::new(None));
            let board = repo_board(dir.path()).with_committer(committer.clone());
            let plan = create(&board, "Stale spec");
            complete_steps(&board, &plan.id);
            assert!(matches!(
                board.try_close(&plan.id, &FakeLedger::passing()).await,
                CloseOutcome::Closed { .. }
            ));
            // The capability map is recorded late, exactly as a project learns
            // its own ownership after the fact.
            std::fs::write(
                repo_openspec(dir.path()).join("config.yaml"),
                "governed_files:\n  importer:\n    - src/import.rs\n",
            )
            .unwrap();
            let closed = board
                .get(&plan.id)
                .unwrap()
                .closed_at_ms
                .expect("the close stamps the time the cutoff compares against");

            // The capability's spec.md was first committed a minute after the
            // plan closed: the plan owed nothing then, so it is not debt now.
            committer.set(Some(closed + 60_000));
            let report = board.hygiene().await.expect("hygiene");
            assert!(report.needs_backfill.is_empty(), "{report:?}");

            // Committed a minute before the close: the plan owes its entry.
            committer.set(Some(closed - 60_000));
            let report = board.hygiene().await.expect("hygiene");
            assert_eq!(report.needs_backfill.len(), 1, "{report:?}");
            assert_eq!(report.needs_backfill[0].0, plan.id);
            assert_eq!(report.needs_backfill[0].2, "importer");

            // An unknown first commit counts the plan instead of hiding it.
            committer.set(None);
            let report = board.hygiene().await.expect("hygiene");
            assert_eq!(report.needs_backfill.len(), 1, "{report:?}");
        }
    }

    fn close_evidence(
        merges: &[&str],
        docs_only: bool,
        lead_check_configured: bool,
    ) -> CloseEvidence {
        CloseEvidence {
            merges: merges.iter().map(|m| m.to_string()).collect(),
            docs_only,
            lead_check_configured,
        }
    }

    fn one_step_plan(board: &PlanBoard, title: &str) -> BoardPlan {
        board
            .create(PlanDraft {
                steps: vec!["**Fix parser** — edit src/import.rs".to_string()],
                ..draft(title)
            })
            .expect("create")
    }

    #[tokio::test]
    async fn a_one_step_plan_needs_a_lead_check_and_a_closing_verification() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        board.set_external_lead_attached(true);
        let plan = one_step_plan(&board, "One step");
        complete_steps(&board, &plan.id);
        let ledger = FakeLedger::with_evidence(close_evidence(&["aaa1111"], false, true));

        let CloseOutcome::Blocked { reasons } = board.try_close(&plan.id, &ledger).await else {
            panic!("expected Blocked");
        };
        assert_eq!(reasons.len(), 2, "{reasons:?}");
        assert_eq!(
            reasons[0],
            "no passing lead check covers this plan's 1 merge(s) yet: run team_run_checks with no worker_id (Mnemo starts it itself after the merge that leaves only the lead check missing); its pass is recorded here and the close is retried"
        );
        assert_eq!(
            reasons[1],
            "no closing verification is recorded: re-run the user's scenarios and the plan's acceptance scenarios end to end on the integrated tree, then call plan_step_done with plan_id and closing_verification saying what you exercised and what you saw (passing tests alone are not a verification)"
        );
    }

    #[tokio::test]
    async fn a_recorded_lead_check_lets_the_plan_close() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = one_step_plan(&board, "Needs lead check");
        complete_steps(&board, &plan.id);
        let ledger = FakeLedger::with_evidence(close_evidence(&["m1"], false, true));

        let CloseOutcome::Blocked { reasons } = board.try_close(&plan.id, &ledger).await else {
            panic!("expected Blocked");
        };
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert!(
            reasons[0].starts_with("no passing lead check covers this plan's 1 merge(s) yet"),
            "{reasons:?}"
        );
        assert!(
            board
                .record_lead_check(&plan.id, "tip1234567890", &["m1".to_string()])
                .unwrap()
        );
        let CloseOutcome::Closed { report_path, .. } = board.try_close(&plan.id, &ledger).await
        else {
            panic!("expected Closed");
        };
        let report = std::fs::read_to_string(report_path).unwrap();
        assert!(report.contains("## Close gates"), "{report}");
        assert!(
            report.contains("- Lead check: passed at tip12345 with all 1 merge(s) of this plan in it."),
            "{report}"
        );
        assert!(
            report.contains("- Closing verification: not required: no external lead is attached."),
            "{report}"
        );
    }

    #[tokio::test]
    async fn a_lead_check_without_the_latest_merge_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = one_step_plan(&board, "Stale lead check");
        complete_steps(&board, &plan.id);
        board
            .record_lead_check(&plan.id, "tip1234567890", &["m1".to_string()])
            .unwrap();
        let ledger = FakeLedger::with_evidence(close_evidence(&["m1", "m2"], false, true));

        let CloseOutcome::Blocked { reasons } = board.try_close(&plan.id, &ledger).await else {
            panic!("expected Blocked");
        };
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert_eq!(
            reasons[0],
            "the passing lead check recorded at tip12345 does not hold the plan's current 2 merge(s): run team_run_checks with no worker_id again"
        );
    }

    #[tokio::test]
    async fn a_closing_verification_lets_the_plan_close_and_is_quoted() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        board.set_external_lead_attached(true);
        let plan = one_step_plan(&board, "Needs verification");
        complete_steps(&board, &plan.id);
        let ledger = FakeLedger::with_evidence(close_evidence(&["m1"], false, false));

        let CloseOutcome::Blocked { reasons } = board.try_close(&plan.id, &ledger).await else {
            panic!("expected Blocked");
        };
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert_eq!(
            reasons[0],
            "no closing verification is recorded: re-run the user's scenarios and the plan's acceptance scenarios end to end on the integrated tree, then call plan_step_done with plan_id and closing_verification saying what you exercised and what you saw (passing tests alone are not a verification)"
        );
        let text = "Ran the importer scenario end to end on the merged tree and saw every row land in order.";
        assert!(text.len() >= 60, "test text should be at least 60 characters");
        board
            .record_closing_verification(&plan.id, text, &["m1".to_string()])
            .unwrap();
        let CloseOutcome::Closed { report_path, .. } = board.try_close(&plan.id, &ledger).await
        else {
            panic!("expected Closed");
        };
        let report = std::fs::read_to_string(report_path).unwrap();
        assert!(report.contains("## Close gates"), "{report}");
        assert!(
            report.contains("- Lead check: not required: no lead-check command is configured in .coding/checks.toml."),
            "{report}"
        );
        assert!(
            report.contains(&format!("- Closing verification: {text}")),
            "{report}"
        );
    }

    #[tokio::test]
    async fn a_closing_verification_before_the_latest_merge_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        board.set_external_lead_attached(true);
        let plan = one_step_plan(&board, "Stale verification");
        complete_steps(&board, &plan.id);
        let text = "Ran the importer scenario end to end on the merged tree and saw every row land in order.";
        board
            .record_closing_verification(&plan.id, text, &["m1".to_string()])
            .unwrap();
        let ledger = FakeLedger::with_evidence(close_evidence(&["m1", "m2"], false, false));

        let CloseOutcome::Blocked { reasons } = board.try_close(&plan.id, &ledger).await else {
            panic!("expected Blocked");
        };
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert_eq!(
            reasons[0],
            "the closing verification was recorded before the latest merge: verify the integrated tree again and record it with plan_step_done closing_verification"
        );
    }

    #[tokio::test]
    async fn research_docs_only_and_unmerged_plans_skip_both_gates() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        board.set_external_lead_attached(true);

        let research = board
            .create(PlanDraft {
                kind: PlanKind::Research,
                steps: vec!["Investigate the importer (no-code research)".to_string()],
                ..draft("Research close")
            })
            .unwrap();
        complete_steps(&board, &research.id);
        let ledger = FakeLedger::with_evidence(close_evidence(&["m1"], false, true));
        let CloseOutcome::Closed { report_path, .. } =
            board.try_close(&research.id, &ledger).await
        else {
            panic!("a research plan closes without either gate");
        };
        let report = std::fs::read_to_string(report_path).unwrap();
        assert!(
            report.contains("- Lead check: not required: research plans are exempt."),
            "{report}"
        );
        assert!(
            report.contains("- Closing verification: not required: research plans are exempt."),
            "{report}"
        );

        let docs = one_step_plan(&board, "Docs only");
        complete_steps(&board, &docs.id);
        let ledger = FakeLedger::with_evidence(close_evidence(&["m1"], true, true));
        let CloseOutcome::Closed { report_path, .. } = board.try_close(&docs.id, &ledger).await
        else {
            panic!("a docs-only plan closes without either gate");
        };
        let report = std::fs::read_to_string(report_path).unwrap();
        assert!(
            report.contains(
                "- Lead check: not required: every merge of this plan changed Markdown files only."
            ),
            "{report}"
        );
        assert!(
            report.contains(
                "- Closing verification: not required: every merge of this plan changed Markdown files only."
            ),
            "{report}"
        );

        let unmerged = one_step_plan(&board, "Unmerged");
        complete_steps(&board, &unmerged.id);
        let ledger = FakeLedger::with_evidence(close_evidence(&[], true, true));
        let CloseOutcome::Closed { report_path, .. } = board
            .try_close(&unmerged.id, &ledger)
            .await
        else {
            panic!("a plan that merged nothing closes without either gate");
        };
        let report = std::fs::read_to_string(report_path).unwrap();
        assert!(
            report.contains("- Lead check: not required: the plan merged no worker change."),
            "{report}"
        );
        assert!(
            report.contains("- Closing verification: not required: the plan merged no worker change."),
            "{report}"
        );
    }

    #[test]
    fn a_short_closing_verification_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = one_step_plan(&board, "Short verification");
        let err = board
            .record_closing_verification(
                &plan.id,
                &"x".repeat(CLOSING_VERIFICATION_MIN_CHARS - 1),
                &["m1".to_string()],
            )
            .unwrap_err();
        assert!(err.contains("at least 40 characters"), "{err}");
        let got = board.get(&plan.id).unwrap();
        assert_eq!(got.closing_verification, None);
        let markdown = board.read_markdown(&plan.id).unwrap();
        assert!(!markdown.contains("closing verification recorded"), "{markdown}");
    }

    #[test]
    fn awaits_lead_check_only_when_the_lead_check_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let evidence = close_evidence(&["m1"], false, true);

        let done = one_step_plan(&board, "All done");
        complete_steps(&board, &done.id);
        assert!(board.awaits_lead_check(&done.id, &evidence));
        board
            .record_lead_check(&done.id, "tip1234567890", &["m1".to_string()])
            .unwrap();
        assert!(!board.awaits_lead_check(&done.id, &evidence));

        // A merge list in another order is the same set.
        let reordered = one_step_plan(&board, "Reordered merges");
        complete_steps(&board, &reordered.id);
        let reordered_evidence = close_evidence(&["m2", "m1"], false, true);
        board
            .record_lead_check(&reordered.id, "tip2234567890", &["m1".to_string(), "m2".to_string()])
            .unwrap();
        assert!(!board.awaits_lead_check(&reordered.id, &reordered_evidence));

        let integration = one_step_plan(&board, "Integration only");
        board.ensure_integration_step(&integration.id, &[0]).unwrap();
        board.tick(&integration.id, 0, "merged").unwrap();
        assert!(board.awaits_lead_check(&integration.id, &evidence));

        let pending = create(&board, "Another step undone");
        board.tick(&pending.id, 0, "merged").unwrap();
        assert!(!board.awaits_lead_check(&pending.id, &evidence));

        let docs = one_step_plan(&board, "Docs only");
        complete_steps(&board, &docs.id);
        assert!(!board.awaits_lead_check(&docs.id, &close_evidence(&["m1"], true, true)));
        assert!(!board.awaits_lead_check(&docs.id, &close_evidence(&["m1"], false, false)));
    }

    #[test]
    fn a_workers_brief_leaves_out_the_close_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let plan = create(&board, "Worker brief");
        let text = "Ran the importer scenario end to end on the merged tree and saw every row land in order.";
        board
            .record_lead_check(&plan.id, "tip1234567890", &["m1".to_string()])
            .unwrap();
        board
            .record_closing_verification(&plan.id, text, &["m1".to_string()])
            .unwrap();

        let brief = board.brief_for(&plan.id, 1).unwrap();
        assert!(!brief.contains("lead check passed at"), "{brief}");
        assert!(!brief.contains("closing verification recorded"), "{brief}");
        assert!(!brief.contains(text), "{brief}");
    }
}

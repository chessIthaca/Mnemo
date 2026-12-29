// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The plan-board tools of the Mnemo2 lead (`.coding/design/mnemo2.md`
//! Phase 6): `plan_create`, `plan_update`, `plan_show`, `plan_list`,
//! `plan_step_done`, `plan_abandon`. They replace the classic
//! `create_plan` / `update_plan` / `complete_step` / `finish` /
//! `abandon_plan` in TeamLead mode and are `AutoRun` — they only rewrite the
//! project's own `.coding/plans/` and `.coding/reviews/` bookkeeping.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use crate::app::openspec::SpecEdit;
use crate::app::plan_board::{
    spec_change_bullets, BoardPlan, BoardStatus, CloseOutcome, FindingStatus, PlanBoard, PlanDraft,
    PlanEdit, NO_DURABLE_RECORD_NUDGE,
};
use crate::app::team_ledger::TeamLedger;
use crate::app::tool::workflow::plan::StepNumber;
use crate::app::workflow::PlanKind;
use crate::openspec::Delta;
use crate::provider::ToolSchema;
use crate::tool::{SafetyLevel, Tool, ToolCategory, ToolResult};

/// How many closed plans `plan_list` shows after the open ones.
const CLOSED_SHOWN: usize = 5;

/// Parse a tool call's arguments or return the sanitized error result.
fn parse_args<T: serde::de::DeserializeOwned>(
    name: &str,
    args: serde_json::Value,
) -> Result<T, ToolResult> {
    serde_json::from_value(args).map_err(|e| {
        ToolResult::error(crate::tool::error_message::sanitize_arguments_error(
            name, &e,
        ))
    })
}

fn kind_from(token: Option<&str>) -> Result<PlanKind, String> {
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        None | Some("implementation") => Ok(PlanKind::Implementation),
        Some("research") => Ok(PlanKind::Research),
        Some("bug_fixing") => Ok(PlanKind::BugFixing),
        Some(other) => Err(format!(
            "unknown kind '{other}' — use implementation, research, or bug_fixing"
        )),
    }
}

/// One line per step: mark, number, header or the start of the text.
fn step_lines(plan: &BoardPlan) -> String {
    plan.steps
        .iter()
        .map(|s| {
            let label = s.header.as_deref().unwrap_or(&s.text);
            let label: String = label.chars().take(100).collect();
            format!("[{}] {}. {label}", if s.done { 'x' } else { ' ' }, s.number)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn plan_data(plan: &BoardPlan) -> serde_json::Value {
    serde_json::to_value(plan).unwrap_or(serde_json::Value::Null)
}

/// JSON schema for the OpenSpec delta arrays shared by create and update.
fn spec_deltas_schema() -> serde_json::Value {
    let scenario = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "when": {"type": "array", "items": {"type": "string"}},
            "then": {"type": "array", "items": {"type": "string"}},
            "and": {"type": "array", "items": {"type": "string"}}
        },
        "required": ["name", "when", "then"]
    });
    let requirement = json!({
        "type": "object",
        "properties": {
            "requirement": {"type": "string"},
            "text": {"type": "string", "description": "Normative text containing SHALL or MUST."},
            "why": {"type": "string", "description": "Why the rule exists: the problem it solves and the alternatives rejected. Required for an added or modified requirement, at least 40 characters."},
            "decisions": {"type": "array", "items": {"type": "string"}, "description": "The decisions that shaped the rule, one per entry. Kept in the requirement's Decisions block."},
            "change": {"type": "string", "description": "A one-line note for the requirement's History entry when the plan closes: what this plan changed. Not rendered anywhere else."},
            "revised_because": {"type": "string", "description": "Required when this call adds or modifies a requirement this same plan already added or modified: why the earlier version was rejected (at least 10 characters). Either `added` or `modified` may carry the revision; it is archived as a 'Superseded during plan' Decisions line."},
            "scenarios": {"type": "array", "items": scenario}
        },
        "required": ["requirement", "text", "scenarios"]
    });
    json!({
        "type": "array",
        "description": "OpenSpec changes for capabilities under .coding/openspec/specs/. Required when the plan's steps touch a capability's governed files (.coding/openspec/config.yaml governed_files). Deltas are validated against the current spec and earlier deltas on the same plan; their scenarios also serve as acceptance scenarios. An added or modified requirement needs a `why` of at least 40 characters and may carry `decisions` and a one-line `change` note; a renamed or removed one needs neither.",
        "items": {
            "type": "object",
            "properties": {
                "capability": {"type": "string", "description": "Capability folder name, usually kebab-case."},
                "added": {"type": "array", "items": requirement.clone()},
                "modified": {"type": "array", "items": requirement},
                "removed": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "requirement": {"type": "string"},
                            "reason": {"type": "string"}
                        },
                        "required": ["requirement", "reason"]
                    }
                },
                "renamed": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "from": {"type": "string"},
                            "to": {"type": "string"}
                        },
                        "required": ["from", "to"]
                    }
                }
            },
            "required": ["capability"]
        }
    })
}

/// JSON schema for the OpenSpec prose edits shared by create and update.
///
/// A prose section is changed through the plan, never by hand: the close
/// archives the old body, records the change note and appends one spec-level
/// History line. Requirements, History and Removed Requirements are refused.
fn spec_edits_schema() -> serde_json::Value {
    json!({
        "type": "array",
        "description": "OpenSpec prose sections this plan replaces at close, one per entry. Use for the Purpose or another '## ' section (for example 'Open questions' or 'Roster'); requirements change through spec_deltas. The section body is replaced whole, the old body is archived and the plan's spec-level History line names the change note. 'Requirements', 'History' and 'Removed Requirements' cannot be edited this way.",
        "items": {
            "type": "object",
            "properties": {
                "capability": {"type": "string", "description": "Capability folder name under .coding/openspec/specs/, or one this call's spec_deltas create."},
                "section": {"type": "string", "description": "Section title without the '## ': 'Purpose' or another prose section title. Titles are case-sensitive."},
                "text": {"type": "string", "description": "The section's new body."},
                "change": {"type": "string", "description": "One-line note (1..160 characters) recorded in the spec's History: what changed and why."}
            },
            "required": ["capability", "section", "text", "change"]
        }
    })
}

/// JSON schema for the explicit no-spec-impact declaration shared by
/// `plan_create` and `plan_update`.
fn spec_impact_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "none": {"type": "boolean", "description": "True declares this call adds no specified behavior."},
            "reason": {"type": "string", "description": "Why no spec delta is needed; required when none is true."}
        },
        "required": ["none", "reason"],
        "description": "Explicit no-spec-impact declaration: exempts the steps this call adds from the spec-impact gate that otherwise requires a spec delta for every capability whose governed files they touch."
    })
}

/// JSON schema for `from_file`, shared by `plan_create` and `plan_update`: the
/// Markdown plan file the prose fields can come from.
fn from_file_schema(update: bool) -> serde_json::Value {
    let (fields, headings) = if update {
        (
            "context_append (Context), add_steps (Steps), add_acceptance_scenarios (Acceptance \
             scenarios) and interface (Interfaces, entries joined by a blank line); the file \
             must have no title line and no Goal section",
            "`## Context`, `## Steps`, `## Interfaces`, `## Acceptance scenarios`",
        )
    } else {
        (
            "title, goal, context, steps, interfaces and acceptance_scenarios",
            "`## Goal`, `## Context`, `## Steps`, `## Interfaces`, `## Acceptance scenarios`",
        )
    };
    json!({
        "type": "string",
        "description": format!(
            "Project-relative path to a Markdown file under .coding/tmp/plan-drafts/ (write it \
             with a file tool: no JSON escaping) that supplies the prose fields {fields}. A field \
             sent in the call wins over the file; the file is never changed. Format: a first \
             `# <title>` line, then any of {headings} (exact headings; every other line, \
             including `##`/`###` lines and fenced code, stays in its section). Under Steps each \
             `### <header>` line starts a step (it becomes `**<header>** <text>`); under \
             Interfaces and Acceptance scenarios each top-level `- ` bullet is one entry, and \
             indented lines continue it. Structured fields (spec_deltas, spec_edits, \
             spec_impact, kind, bug) stay JSON."
        )
    })
}

/// The minimum length of a delta requirement's `why`, in characters.
const WHY_MIN_CHARS: usize = 40;

/// One refusal line per added or modified requirement whose `why` is missing
/// or shorter than [`WHY_MIN_CHARS`] characters.
///
/// The plan tools are the enforcement point: a plan already on the board is
/// never re-validated and closing never requires a why, so only the call's own
/// new deltas are checked. Renamed and removed deltas never need a why.
fn missing_why(deltas: &[Delta]) -> Option<String> {
    let mut issues = Vec::new();
    for delta in deltas {
        for requirement in delta.added.iter().chain(delta.modified.iter()) {
            if requirement.why.trim().chars().count() >= WHY_MIN_CHARS {
                continue;
            }
            issues.push(format!(
                "spec delta for '{}': requirement '{}' needs a `why` of at least {WHY_MIN_CHARS} characters: the problem it solves and the alternatives rejected",
                delta.capability, requirement.name
            ));
        }
    }
    if issues.is_empty() {
        None
    } else {
        Some(issues.join("\n"))
    }
}

// ── advisory spec notes ───────────────────────────────────────────────────

/// The heading the advisory spec notes are appended under.
const SPEC_NOTES_HEADING: &str = "\n\nSpec notes (advisory; nothing was refused):";

/// The spec gaps of one step's text and its plan context, in a fixed order.
/// Advisory only: the caller notes them in the success output and never
/// refuses the plan. A `no-code` step is exempt — it has no signatures or
/// tests to name. Counts words over both step and context; checks for test
/// and done across both.
fn spec_gaps(step_text: &str, context: &str) -> Vec<&'static str> {
    let lower = format!("{step_text} {context}").to_lowercase();
    if lower.contains("no-code") {
        return Vec::new();
    }
    let mut gaps = Vec::new();
    let word_count = step_text.split_whitespace().count() + context.split_whitespace().count();
    if word_count < 60 {
        gaps.push("under 60 words");
    }
    if !lower.contains("test") {
        gaps.push("no tests named");
    }
    if !lower.contains("done") {
        gaps.push("no done checklist");
    }
    gaps
}

/// The advisory note block for `steps` (1-based number + text), or the empty
/// string when every step is a full spec. The plan is already created or
/// updated when this runs, so a gap is noted, never enforced. Counts words
/// and checks for tests/done-checklist over both each step and the context.
fn spec_notes(steps: &[(usize, &str)], context: &str) -> String {
    let mut lines = Vec::new();
    for &(number, text) in steps {
        let gaps = spec_gaps(text, context);
        if !gaps.is_empty() {
            lines.push(format!("- step {number}: {}", gaps.join(", ")));
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("{SPEC_NOTES_HEADING}\n{}", lines.join("\n"))
    }
}

// ── plan_create ───────────────────────────────────────────────────────────

/// The explicit no-spec-impact declaration of `plan_create`: `none`
/// with a reason exempts the plan from the spec-impact gate.
#[derive(Debug, Deserialize)]
struct SpecImpact {
    #[serde(default)]
    none: bool,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Deserialize)]
struct CreateArgs {
    title: String,
    goal: String,
    context: String,
    steps: Vec<String>,
    /// The id of a held draft this call resumes (resolved before parsing).
    #[serde(default)]
    draft_id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    bug: Option<String>,
    #[serde(default)]
    interfaces: Vec<String>,
    #[serde(default)]
    acceptance_scenarios: Vec<String>,
    #[serde(default)]
    spec_deltas: Vec<Delta>,
    #[serde(default)]
    spec_edits: Vec<SpecEdit>,
    #[serde(default)]
    sections: Option<BTreeMap<String, String>>,
    #[serde(default)]
    backlog_id: Option<String>,
    #[serde(default)]
    spec_impact: Option<SpecImpact>,
}

/// Turn a refused `plan_create` into one that holds its arguments as a draft.
///
/// The refusal gains the draft id and the retry hint, so the retry sends the
/// id plus only the fields to change instead of the whole plan. A failed save
/// returns the plain error: the refusal still names the issue, the lead just
/// resends the whole plan.
fn hold_refusal(
    root: &Path,
    args: &serde_json::Value,
    draft_id: Option<&str>,
    error: String,
) -> ToolResult {
    match crate::app::plan_drafts::save_draft(root, args, draft_id) {
        Ok(id) => ToolResult::error(format!(
            "{error}\n{}",
            crate::app::plan_drafts::retry_hint(&id)
        )),
        Err(_) => ToolResult::error(error),
    }
}

/// Append the advisory spec-drift preview to a plan tool's result.
///
/// The preview refuses nothing: it names the spec statements the plan's changes
/// contradict as they stand when the changes are recorded, so the lead can fix
/// the spec text before work starts. The close-time drift pass stays the gate.
fn append_drift_preview(output: &mut String, items: &[String]) {
    if items.is_empty() {
        return;
    }
    output.push_str(&format!(
        "\n\nSpec drift preview (advisory; the close gate blocks on these): {} item(s)",
        items.len()
    ));
    for item in items {
        output.push_str(&format!("\n- {item}"));
    }
    output.push_str(
        "\nFix them now with plan_update spec_edits or a modified requirement; the close checks again.",
    );
}

/// Run the advisory spec-drift preview for a plan tool's result.
///
/// With a lead notice channel wired the check starts in the background and the
/// result only says so; the findings follow as one lead notice. Without one the
/// preview runs now and rides the result.
async fn run_drift_preview(board: &Arc<PlanBoard>, plan_id: &str, output: &mut String) {
    if board.start_drift_preview(plan_id) {
        output.push_str(
            "\n\nSpec drift preview: checking the touched specs in the background; a notice \
             follows only if it finds a contradiction or a spec does not finish.",
        );
        return;
    }
    let preview = board.drift_preview(plan_id).await;
    append_drift_preview(output, &preview);
}

/// `plan_create` — open a new plan on the board.
pub struct PlanCreateTool {
    board: Arc<PlanBoard>,
}

impl PlanCreateTool {
    pub fn new(board: Arc<PlanBoard>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for PlanCreateTool {
    fn name(&self) -> &str {
        "plan_create"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "plan_create",
            "Before sending: (1) every step names the file paths it touches; (2) run spec_owners \
             on those files and add a spec_deltas entry per governing capability, or spec_impact \
             none with a reason; (3) as the external lead, run memory_search first. A refused \
             plan is held as a draft: retry with draft_id plus only the changed fields. \
             Open a new plan on the board. Plan ALL real work first; any number of plans may \
             run at once. The plan is the record of intent that every worker receives, so put \
             the substance in `context`: why the work exists, constraints, intent, decisions already \
             taken, file anchors, how to verify; code carries none of it. Context is stable \
             intent that every worker reads, so never put execution state in it (commits, \
             review status, what is next belongs in plan_update `progress`). When two steps \
             touch the same file or module boundary, record the contract in `interfaces` \
             (or later with plan_update `interface`) before dispatching them. A bug_fixing \
             plan's context must name its regression test (which test, which file, how it fails \
             without the fix). One step per independently deliverable unit. List the observable \
             outcomes in `acceptance_scenarios` (or add them later with plan_update \
             `add_acceptance_scenarios`): workers receive them, and a review_risk='high' \
              dispatch on this plan requires at least one. OpenSpec `spec_deltas` are checked \
              against .coding/openspec/specs/; delta scenarios also count as acceptance \
             scenarios. An added or modified requirement needs a `why` of at least 40 characters \
             (the problem it solves and the alternatives rejected), may carry `decisions`, and \
             takes a one-line `change` note for its History entry. A plan that changes no \
             specified behavior declares that explicitly with `spec_impact`. \
             When the plan fulfils a backlog idea handed over with Plan this, pass its \
             `backlog_id` to mark the item done with this plan (an unknown id only warns). \
             A refused plan is held as a draft: title, goal, context and steps are required \
             unless draft_id names one. Delegate each step with team_dispatch(plan_id, step, \
             ...). The plan stays on disk after it closes. A plan of several KB is easier to \
             write as a Markdown file than as one JSON string: write it with a file tool \
             under .coding/tmp/plan-drafts/ and pass `from_file`.",
            json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": "Short plan title."},
                    "goal": {"type": "string", "description": "The outcome, in one or two sentences."},
                    "context": {"type": "string", "description": "The record of intent, min 40 chars; workers read it. State WHY the work exists, the CONSTRAINTS, the key DECISIONS already taken, exact file paths/symbols, and the verification commands. Stable intent only; no execution state (commits, review status, next actions). Code does not carry this."},
                    "steps": {"type": "array", "items": {"type": "string"}, "description": "Ordered steps, each a bold **header** followed by the decisions a cheaper model needs: the intent (what must be true when done), the files, any new or changed contract with its exact shape (signature, data shape, wire format), the rules and edge cases, known traps, each test by name with what it must prove, a done checklist, and the files not to touch. Leave function bodies and test code to the worker; spell out code only where the choice is subtle. Detail shared by several steps belongs once in `context`."},
                    "kind": {"type": "string", "enum": ["implementation", "research", "bug_fixing"], "description": "Default implementation. bug_fixing needs `bug` and, to close, a recorded regression test."},
                    "bug": {"type": "string", "description": "The symptom (bug_fixing only)."},
                    "interfaces": {"type": "array", "items": {"type": "string"}, "description": "Contracts between steps, one per entry: exports, signatures, data shapes, file ownership, e.g. \"`src/game.js` — exports `Game` as a named export; UI owns rendering and must not modify it\". Record one whenever two steps touch the same file or module boundary, before dispatching them."},
                    "acceptance_scenarios": {"type": "array", "items": {"type": "string"}, "description": "Observable outcomes the finished work must show, one per entry: a command and its result, a persisted state, a concurrency or security property, a UI behavior. Kept in the plan's '## Acceptance scenarios' section and given to every worker; a review_risk='high' dispatch requires at least one."},
                    "spec_deltas": spec_deltas_schema(),
                    "spec_edits": spec_edits_schema(),
                    "sections": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Additional OpenSpec artifact markdown keyed by artifact id. The schema's refusal names any required section and supplies its template and rules."},
                    "backlog_id": {"type": "string", "description": "The id of the backlog item this plan fulfils (the id a Plan this notice named). The item is marked done with this plan's id and title; an unknown id is only a warning."},
                    "draft_id": {"type": "string", "description": "The id of a plan held as a draft by an earlier refusal. Send it with only the fields to change; a retry of the held plan sends the draft id alone and it is created. A successful create removes the draft."},
                    "step_edits": {"type": "array", "items": {"type": "object", "properties": {"step": {"type": "integer", "minimum": 1, "description": "1-based step number in the held draft."}, "text": {"type": "string", "description": "The step's new full text."}}, "required": ["step", "text"]}, "description": "Patch single steps of a draft named by draft_id. A step past the end is refused — send `steps` whole to add steps."},
                    "spec_impact": spec_impact_schema(),
                    "from_file": from_file_schema(false),
                },
                "required": []
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        // Resume a held draft before any parsing: the retry sends the draft id
        // plus only the fields to change (plan f189c640).
        let root = self.board.project_root();
        let args = match crate::app::plan_drafts::resolve_draft(root, args) {
            Ok(args) => args,
            Err(error) => return ToolResult::error(format!("plan_create failed: {error}")),
        };
        // Prose can come from a Markdown draft file; expand it before the
        // missing-field check and before a refusal holds the arguments, so a
        // held draft carries the file's fields and needs no file to retry.
        let args = match crate::app::plan_drafts::resolve_plan_file(root, args, false) {
            Ok(args) => args,
            Err(error) => return ToolResult::error(format!("plan_create failed: {error}")),
        };
        if args
            .get("draft_id")
            .and_then(serde_json::Value::as_str)
            .is_none()
        {
            let missing: Vec<&str> = ["title", "goal", "context", "steps"]
                .into_iter()
                .filter(|field| args.get(field).is_none())
                .collect();
            if !missing.is_empty() {
                return ToolResult::error(format!(
                    "plan_create needs title, goal, context and steps (or draft_id of a held \
                     draft, or from_file naming a Markdown plan file); missing: {}",
                    missing.join(", ")
                ));
            }
        }
        // The merged arguments as a refusal holds them; `draft_id` names the
        // draft to overwrite or delete.
        let held = args.clone();
        let args: CreateArgs = match parse_args(self.name(), args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let draft_id = args.draft_id.clone();
        let kind = match kind_from(args.kind.as_deref()) {
            Ok(k) => k,
            Err(e) => return ToolResult::error(e),
        };
        if let Some(missing) = missing_why(&args.spec_deltas) {
            return hold_refusal(root, &held, draft_id.as_deref(), missing);
        }
        let query = match &args.bug {
            Some(bug) => format!("{} {} {bug}", args.title, args.goal),
            None => format!("{} {}", args.title, args.goal),
        };
        let draft = PlanDraft {
            title: args.title.clone(),
            goal: args.goal,
            context: args.context,
            kind,
            bug: args.bug.clone(),
            steps: args.steps,
            interfaces: args.interfaces,
            acceptance: args.acceptance_scenarios,
            spec_deltas: args.spec_deltas,
            spec_edits: args.spec_edits,
            no_spec_impact: args
                .spec_impact
                .and_then(|impact| impact.none.then_some(impact.reason)),
        };
        let plan = match self
            .board
            .create_with_sections(draft, args.sections.unwrap_or_default())
        {
            Ok(plan) => plan,
            Err(error) => {
                return hold_refusal(
                    root,
                    &held,
                    draft_id.as_deref(),
                    format!("plan_create failed: {error}"),
                )
            }
        };
        if let Some(id) = draft_id.as_deref() {
            crate::app::plan_drafts::discard_draft(root, id);
        }
        let mut output = format!(
            "Created plan {} \"{}\" ({}) with {} steps:\n{}\nDelegate with team_dispatch(plan_id: \"{}\", step: N, ...).",
            plan.id,
            plan.title,
            plan.kind,
            plan.steps.len(),
            step_lines(&plan),
            plan.id
        );
        for reminder in self.board.spec_reminders(&plan) {
            output.push_str(&format!("\n\n{reminder}"));
        }
        // Ownership warnings: a step naming a file under a configured source
        // root that no capability owns is advisory here; strict_ownership
        // refuses it in the board instead.
        let step_texts: Vec<String> = plan.steps.iter().map(|s| s.text.clone()).collect();
        for warning in self.board.ownership_warnings(&step_texts) {
            output.push_str(&format!("\n\n{warning}"));
        }
        // Advisory spec notes: a thin step is noted, never refused — the plan
        // already exists, and the lead decides whether the step is enough.
        let step_specs: Vec<(usize, &str)> = plan
            .steps
            .iter()
            .map(|s| (s.number, s.text.as_str()))
            .collect();
        output.push_str(&spec_notes(&step_specs, &plan.context));
        // The Plan-this link: the backlog item the lead was handed becomes
        // done, its idea now living as this plan. Pure bookkeeping — an
        // unknown id warns, never refuses the created plan.
        if let Some(backlog_id) = args.backlog_id.as_deref() {
            if self.board.link_backlog_item(backlog_id, &plan) {
                output.push_str(&format!(
                    "\n\nBacklog item {backlog_id} is done — it became plan {} \"{}\".",
                    plan.id, plan.title
                ));
            } else {
                output.push_str(&format!(
                    "\n\nWarning: backlog item {backlog_id} was not marked done — \
                     there is no live pending or in-flight idea with that id. \
                     The plan is unaffected."
                ));
            }
        }
        // Passive recall rides the result, like create_plan, but narrowed
        // (plan fb2770b8): the rider carries only DECISION/HOW/BUG hits this
        // plan does not already cite, so the plan's own text is passed with
        // the query. Best-effort; never blocks creation.
        let plan_text = std::iter::once(plan.context.as_str())
            .chain(plan.steps.iter().map(|step| step.text.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(rider) = crate::tool::steering::plan_recall_block(
            self.board.memory(),
            &args.title,
            &query,
            args.bug.as_deref(),
            &plan_text,
        )
        .await
        {
            output.push_str(&rider);
        }
        // The advisory contradiction preview: what the spec changes this plan
        // records contradict today, so the lead fixes the spec before any work
        // starts. It refuses nothing; the close-time pass stays the gate.
        if !plan.spec_deltas.is_empty() || !plan.spec_edits.is_empty() {
            run_drift_preview(&self.board, &plan.id, &mut output).await;
        }
        ToolResult {
            success: true,
            output,
            data: Some(plan_data(&plan)),
        }
    }
}

// ── plan_update ───────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct UpdateArgs {
    plan_id: String,
    #[serde(default)]
    context_append: Option<String>,
    #[serde(default)]
    decision: Option<String>,
    #[serde(default)]
    interface: Option<String>,
    #[serde(default)]
    progress: Option<String>,
    #[serde(default)]
    add_steps: Vec<String>,
    #[serde(default)]
    add_acceptance_scenarios: Vec<String>,
    #[serde(default)]
    spec_deltas: Vec<Delta>,
    #[serde(default)]
    spec_edits: Vec<SpecEdit>,
    #[serde(default)]
    regression_test: Option<String>,
    #[serde(default)]
    landed_design: bool,
    #[serde(default)]
    sections: Option<BTreeMap<String, String>>,
    #[serde(default)]
    spec_impact: Option<SpecImpact>,
}

/// `plan_update` — record decisions and extend an open plan.
pub struct PlanUpdateTool {
    board: Arc<PlanBoard>,
}

impl PlanUpdateTool {
    pub fn new(board: Arc<PlanBoard>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for PlanUpdateTool {
    fn name(&self) -> &str {
        "plan_update"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "plan_update",
            "Extend an open plan without rewriting what is recorded: record a `decision` (a \
             dated entry in the plan's Decisions — do this whenever you settle a question that \
             workers or a future session must know), record an `interface` contract (exports, \
             signatures, data shapes, file ownership — REQUIRED before dispatching two steps \
             that touch the same file or module boundary), record execution state with \
             `progress` (commits, review status, what is next), append to the context (stable \
             why, constraints, intent only — never status, because every worker brief copies \
             it), add steps, add observable acceptance scenarios (required before a \
              review_risk='high' dispatch), append OpenSpec `spec_deltas` (required when the \
              added steps touch a capability's governed files — the same gate as plan_create — \
              checked against .coding/openspec/specs/ and this plan's earlier deltas; an added \
             or modified requirement needs a `why` of at least 40 characters and may carry \
             `decisions` and a one-line `change` note), declare `spec_impact` none with a \
              reason when the steps added here change no specified behavior, record a \
             bug_fixing plan's regression test, or flag a feature-scale fix with landed_design \
             (closing then needs a \"Landed design\" context paragraph).",
            json!({
                "type": "object",
                "properties": {
                    "plan_id": {"type": "string"},
                    "decision": {"type": "string", "description": "A decision taken and why."},
                    "interface": {"type": "string", "description": "A contract between steps, dated into Interfaces: exports, signatures, data shapes, file ownership. Workers must follow it exactly."},
                    "progress": {"type": "string", "description": "Execution state, dated into Progress: commits, review status, what is next. Not shown to workers."},
                    "context_append": {"type": "string", "description": "A paragraph of stable intent appended to the context (why, constraints). Workers read the context, so never put execution state here; use `progress`."},
                    "add_steps": {"type": "array", "items": {"type": "string"}, "description": "Ordered steps, each a bold **header** followed by the decisions a cheaper model needs: the intent (what must be true when done), the files, any new or changed contract with its exact shape (signature, data shape, wire format), the rules and edge cases, known traps, each test by name with what it must prove, a done checklist, and the files not to touch. Leave function bodies and test code to the worker; spell out code only where the choice is subtle. Detail shared by several steps belongs once in `context`."},
                    "add_acceptance_scenarios": {"type": "array", "items": {"type": "string"}, "description": "Observable outcomes appended to the plan's '## Acceptance scenarios', one per entry; workers receive them, and a review_risk='high' dispatch requires at least one. A scenario already recorded is not repeated."},
                    "regression_test": {"type": "string", "description": "The regression test's bare name exactly as written in the source: the test function name (for example retry_stops_after_three_attempts) or, for a string-titled test, the exact it()/test()/describe() title. No file path, module path (a::b::) or note in parentheses: the plan cannot close until this exact name is found in the code."},
                    "landed_design": {"type": "boolean"},
                    "spec_deltas": spec_deltas_schema(),
                    "spec_edits": spec_edits_schema(),
                    "spec_impact": spec_impact_schema(),
                    "from_file": from_file_schema(true),
                    "sections": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Additional OpenSpec artifact markdown keyed by artifact id; an empty string removes an optional section."}
                },
                "required": ["plan_id"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        // Prose can come from a Markdown draft file (context, steps, scenarios,
        // interfaces); explicit fields win over the file.
        let args =
            match crate::app::plan_drafts::resolve_plan_file(self.board.project_root(), args, true)
            {
                Ok(args) => args,
                Err(error) => return ToolResult::error(format!("plan_update failed: {error}")),
            };
        let args: UpdateArgs = match parse_args(self.name(), args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        if let Some(missing) = missing_why(&args.spec_deltas) {
            return ToolResult::error(missing);
        }
        // Steps this call adds are the plan's tail; their numbers are the
        // plan's own 1-based numbers, so the advisory note can name them.
        let added = args
            .add_steps
            .iter()
            .filter(|s| !s.trim().is_empty())
            .count();
        // The drift preview runs only when this call records spec changes: a
        // progress note never costs a model pass.
        let sent_spec_changes = !args.spec_deltas.is_empty() || !args.spec_edits.is_empty();
        let edit = PlanEdit {
            context_append: args.context_append,
            decision: args.decision,
            interface: args.interface,
            progress_note: args.progress,
            add_steps: args.add_steps,
            add_acceptance: args.add_acceptance_scenarios,
            spec_deltas: args.spec_deltas,
            spec_edits: args.spec_edits,
            regression_test: args.regression_test,
            landed_design: args.landed_design,
            no_spec_impact: args
                .spec_impact
                .and_then(|impact| impact.none.then_some(impact.reason)),
        };
        match self
            .board
            .update_with_sections(&args.plan_id, edit, args.sections)
        {
            Ok(plan) => {
                let mut output = format!(
                    "Updated plan {} \"{}\" ({} steps)",
                    plan.id,
                    plan.title,
                    plan.steps.len()
                );
                for reminder in self.board.spec_reminders(&plan) {
                    output.push_str(&format!("\n{reminder}"));
                }
                if added > 0 {
                    let start = plan.steps.len().saturating_sub(added);
                    // Only the steps this call added can introduce an unowned
                    // file the lead was not already warned about.
                    let added_texts: Vec<String> =
                        plan.steps[start..].iter().map(|s| s.text.clone()).collect();
                    for warning in self.board.ownership_warnings(&added_texts) {
                        output.push_str(&format!("\n{warning}"));
                    }
                    let step_specs: Vec<(usize, &str)> = plan.steps[start..]
                        .iter()
                        .map(|s| (s.number, s.text.as_str()))
                        .collect();
                    output.push_str(&spec_notes(&step_specs, &plan.context));
                }
                if sent_spec_changes {
                    run_drift_preview(&self.board, &plan.id, &mut output).await;
                }
                ToolResult {
                    success: true,
                    output,
                    data: Some(plan_data(&plan)),
                }
            }
            Err(e) => ToolResult::error(format!("plan_update failed: {e}")),
        }
    }
}

// ── plan_show / plan_list ─────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct ShowArgs {
    plan_id: String,
    /// Print done steps in full too; by default they show their header only.
    #[serde(default)]
    full: bool,
}

/// The longest header a done step keeps when it has no bold title.
const DONE_STEP_HEADER_MAX: usize = 120;

/// A done step's header line: its marker and number with the bold title when
/// the step opens with one, else its first [`DONE_STEP_HEADER_MAX`] chars.
fn done_step_header(line: &str) -> String {
    let (marker, rest) = line.split_at(6.min(line.len()));
    // "N. " after the marker, then the step text.
    let (number, text) = match rest.split_once(". ") {
        Some((number, text)) if number.chars().all(|c| c.is_ascii_digit()) => {
            (format!("{number}. "), text)
        }
        _ => (String::new(), rest),
    };
    if let Some(title) = text
        .strip_prefix("**")
        .and_then(|after| after.split_once("**"))
        .map(|(title, _)| title)
    {
        return format!("{marker}{number}**{title}**");
    }
    if text.chars().count() <= DONE_STEP_HEADER_MAX {
        return line.to_string();
    }
    let head: String = text.chars().take(DONE_STEP_HEADER_MAX).collect();
    format!("{marker}{number}{head}…")
}

/// `markdown` with every done step of its `## Steps` section cut to its
/// header line ([`done_step_header`]) and the lines that continue it dropped;
/// open steps and every other section stay as written.
fn abbreviate_done_steps(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut in_steps = false;
    let mut in_done = false;
    let mut abbreviated = 0usize;
    for line in markdown.lines() {
        if line.starts_with("## ") {
            in_steps = line.trim_end() == "## Steps";
            in_done = false;
        } else if in_steps {
            let is_done = line.starts_with("- [x] ") || line.starts_with("- [X] ");
            if is_done {
                in_done = true;
                abbreviated += 1;
                out.push_str(&done_step_header(line));
                out.push('\n');
                continue;
            }
            if line.starts_with("- [") || line.trim().is_empty() {
                in_done = false;
            } else if in_done {
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if abbreviated > 0 {
        out.push_str(&format!(
            "\n({abbreviated} done step(s) shown by header only; plan_show with full: true prints them in full.)\n"
        ));
    }
    out
}

/// `plan_show` — one plan: done steps by their header, the rest in full.
pub struct PlanShowTool {
    board: Arc<PlanBoard>,
}

impl PlanShowTool {
    pub fn new(board: Arc<PlanBoard>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for PlanShowTool {
    fn name(&self) -> &str {
        "plan_show"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "plan_show",
            "Show one plan: status, goal, context, acceptance scenarios, steps, decisions, interfaces, progress. Done steps show their header line only; pass full true to print them in full.",
            json!({
                "type": "object",
                "properties": {
                    "plan_id": {"type": "string"},
                    "full": {"type": "boolean", "description": "Print done steps in full too (default false: header line only)."}
                },
                "required": ["plan_id"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args: ShowArgs = match parse_args(self.name(), args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let plan = match self.board.get(&args.plan_id) {
            Ok(plan) => plan,
            Err(e) => return ToolResult::error(e),
        };
        let markdown = match self.board.read_markdown(&args.plan_id) {
            Ok(text) => text,
            Err(e) => return ToolResult::error(e),
        };
        let markdown = if args.full {
            markdown
        } else {
            abbreviate_done_steps(&markdown)
        };
        let mut output = format!(
            "Plan {} — status: {}\n\n{markdown}",
            plan.id,
            plan.status.as_str()
        );
        // The plain-words spec changes, after the plan markdown's own raw
        // section: what this plan will change, who owns it, and how far it
        // moved inside the plan.
        let changes = spec_change_bullets(&plan.id, &plan.spec_deltas, &plan.spec_edits);
        if !changes.is_empty() {
            output.push_str("\n## Spec changes in plain words\n");
            for line in changes {
                output.push('\n');
                output.push_str(&line);
            }
            output.push('\n');
        }
        // The close-time drift findings, open and resolved: an open one blocks
        // the plan's close until the lead fixes or waives it.
        if !plan.spec_findings.is_empty() {
            output.push_str("\n## Spec drift findings\n");
            for finding in &plan.spec_findings {
                output.push_str(&format!(
                    "\n- drift {} ({}, {}) {}: \"{}\"",
                    finding.id,
                    finding.capability,
                    finding.kind_words(),
                    finding.status.as_str(),
                    finding.excerpt
                ));
                if !finding.reason.is_empty() {
                    output.push_str(&format!(" — {}", finding.reason));
                }
            }
            output.push('\n');
        }
        ToolResult {
            success: true,
            output,
            data: Some(plan_data(&plan)),
        }
    }
}

/// `plan_list` — the board at a glance.
pub struct PlanListTool {
    board: Arc<PlanBoard>,
}

impl PlanListTool {
    pub fn new(board: Arc<PlanBoard>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for PlanListTool {
    fn name(&self) -> &str {
        "plan_list"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "plan_list",
            "List the board: every open plan with its progress, then recently closed plans.",
            json!({"type": "object", "properties": {}}),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, _args: serde_json::Value) -> ToolResult {
        let plans = match self.board.list() {
            Ok(plans) => plans,
            Err(e) => return ToolResult::error(e),
        };
        let mut lines = Vec::new();
        let mut shown = Vec::new();
        let mut closed_shown = 0;
        for plan in &plans {
            if plan.status != BoardStatus::Open {
                if closed_shown >= CLOSED_SHOWN {
                    continue;
                }
                closed_shown += 1;
            }
            let done = plan.steps.iter().filter(|s| s.done).count();
            lines.push(format!(
                "{} [{}] \"{}\" {} {done}/{} steps",
                plan.id,
                plan.status.as_str(),
                plan.title,
                plan.kind,
                plan.steps.len()
            ));
            shown.push(plan);
        }
        let mut output = if lines.is_empty() {
            "The board is empty.".to_string()
        } else {
            lines.join("\n")
        };
        // A spec merge is written by the close and committed by it too; a file
        // left uncommitted is the one state that looks like success and is not.
        let uncommitted = self.board.uncommitted_spec_files().await;
        if !uncommitted.is_empty() {
            output.push_str(&format!(
                "\nWarning: {} uncommitted file(s) under .coding/openspec — commit them \
                 (spec merges must be committed).",
                uncommitted.len()
            ));
        }
        ToolResult {
            success: true,
            output,
            data: Some(serde_json::to_value(&shown).unwrap_or(serde_json::Value::Null)),
        }
    }
}

// ── plan_step_done ────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct StepDoneArgs {
    plan_id: String,
    #[serde(default)]
    step: Option<StepNumber>,
    #[serde(default)]
    note: String,
    #[serde(default)]
    closing_verification: String,
}

/// `plan_step_done` — tick a lead-only step; the plan closes when complete.
pub struct PlanStepDoneTool {
    board: Arc<PlanBoard>,
    ledger: Arc<dyn TeamLedger>,
}

impl PlanStepDoneTool {
    pub fn new(board: Arc<PlanBoard>, ledger: Arc<dyn TeamLedger>) -> Self {
        Self { board, ledger }
    }
}

#[async_trait]
impl Tool for PlanStepDoneTool {
    fn name(&self) -> &str {
        "plan_step_done"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "plan_step_done",
            "Tick a step YOU did yourself (lead-only work). Steps handled by workers tick \
             automatically when their tasks merge; this is refused while the step has an open \
             task. When it was the last step, the plan closes with a review report if the \
             team review passes. With `closing_verification` it also records the lead's \
             closing verification of the integrated tree and tries the close; `step` may be \
             left out when only recording the verification.",
            json!({
                "type": "object",
                "properties": {
                    "plan_id": {"type": "string"},
                    "step": {"type": "integer", "description": "1-based step number. Optional when closing_verification is given."},
                    "note": {"type": "string", "description": "One line: what was done."},
                    "closing_verification": {"type": "string", "description": "What you ran end to end on the integrated tree — the user's scenarios and the plan's acceptance scenarios — and what you saw, at least 40 characters. While an external lead is attached, an implementation or bug_fixing plan that merged code closes only after this is recorded after its latest merge; passing tests alone are not a verification."}
                },
                "required": ["plan_id"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args: StepDoneArgs = match parse_args(self.name(), args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        if args.step.is_none() && args.closing_verification.is_empty() {
            return ToolResult::error("plan_step_done needs step, closing_verification, or both");
        }
        let number = match args.step {
            Some(step) => match step.parse() {
                Ok(n) if n >= 1 => Some(n as usize),
                Ok(_) => return ToolResult::error("step is 1-based"),
                Err(e) => return ToolResult::error(e),
            },
            None => None,
        };
        if let Some(number) = number {
            let open = self
                .ledger
                .open_tasks(&args.plan_id, Some(number - 1))
                .await;
            if !open.is_empty() {
                let tasks = open
                    .iter()
                    .map(|t| format!("{} ({})", t.worker_id, t.status))
                    .collect::<Vec<_>>()
                    .join(", ");
                return ToolResult::error(format!(
                    "plan_step_done refused: step {number} still has open team tasks: {tasks}. \
                     Merge them (team_review, team_merge) or cancel them; the step then ticks on \
                     its own"
                ));
            }
        }
        let mut parts: Vec<String> = Vec::new();
        if !args.closing_verification.is_empty() {
            let evidence = self.ledger.close_evidence(&args.plan_id).await;
            if let Err(e) = self.board.record_closing_verification(
                &args.plan_id,
                &args.closing_verification,
                &evidence.merges,
            ) {
                return ToolResult::error(format!("plan_step_done refused: {e}"));
            }
            parts.push(format!(
                "Closing verification recorded for plan {}.",
                args.plan_id
            ));
        }
        if let Some(number) = number {
            let note = if args.note.trim().is_empty() {
                "done by the lead"
            } else {
                args.note.trim()
            };
            let ticked = match self.board.tick(&args.plan_id, number - 1, note) {
                Ok(ticked) => ticked,
                Err(e) => return ToolResult::error(format!("plan_step_done failed: {e}")),
            };
            parts.push(if ticked {
                format!("Step {number} of plan {} done.", args.plan_id)
            } else {
                format!("Step {number} of plan {} was already done.", args.plan_id)
            });
        }
        let mut output = parts.join(" ");
        match self
            .board
            .try_close(&args.plan_id, self.ledger.as_ref())
            .await
        {
            CloseOutcome::Closed {
                report_path,
                retired_notes,
                knowledge_nudge,
                spec_changes,
                spec_commit,
            } => {
                output.push_str(&format!(" Plan closed; review report: {report_path}"));
                for line in &spec_changes {
                    output.push_str(&format!("\nSpec change: {line}"));
                }
                if let Some(sha) = spec_commit {
                    output.push_str(&format!("\nSpec commit {sha}"));
                }
                if retired_notes > 0 {
                    output.push_str(&format!(
                        " {retired_notes} plan-scoped memory note(s) were retired into that report; re-store any durable fact from them without plan or branch references."
                    ));
                }
                if knowledge_nudge {
                    output.push(' ');
                    output.push_str(NO_DURABLE_RECORD_NUDGE);
                }
            }
            CloseOutcome::NotReady { reasons } => {
                output.push_str(&format!(" Still open:\n- {}", reasons.join("\n- ")));
            }
            CloseOutcome::Blocked { reasons } => {
                output.push_str(&format!(
                    " The plan cannot close yet:\n- {}",
                    reasons.join("\n- ")
                ));
            }
        }
        ToolResult {
            success: true,
            output,
            data: None,
        }
    }
}

// ── plan_abandon ──────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct AbandonArgs {
    plan_id: String,
    reason: String,
}

/// `plan_abandon` — close a plan without review.
pub struct PlanAbandonTool {
    board: Arc<PlanBoard>,
}

impl PlanAbandonTool {
    pub fn new(board: Arc<PlanBoard>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for PlanAbandonTool {
    fn name(&self) -> &str {
        "plan_abandon"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "plan_abandon",
            "Close a plan WITHOUT review, recording why. Last resort: the plan file stays as \
             the record. Its workers stay: stop running ones with team_stop and remove them with \
             team_delete.",
            json!({
                "type": "object",
                "properties": {
                    "plan_id": {"type": "string"},
                    "reason": {"type": "string"}
                },
                "required": ["plan_id", "reason"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args: AbandonArgs = match parse_args(self.name(), args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        if args.reason.trim().is_empty() {
            return ToolResult::error("plan_abandon needs a reason");
        }
        match self.board.abandon(&args.plan_id, &args.reason) {
            Ok(plan) => ToolResult {
                success: true,
                output: format!(
                    "Abandoned plan {} \"{}\". Its workers and branches stay until you remove them: \
                     team_status with plan_id lists them, team_delete removes them (preview first).",
                    plan.id, plan.title
                ),
                data: Some(plan_data(&plan)),
            },
            Err(e) => ToolResult::error(format!("plan_abandon failed: {e}")),
        }
    }
}

// ── plan_spec_finding ─────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct SpecFindingArgs {
    plan_id: String,
    finding_id: String,
    status: String,
    #[serde(default)]
    reason: String,
}

/// `plan_spec_finding` — resolve one close-time spec drift finding.
pub struct PlanSpecFindingTool {
    board: Arc<PlanBoard>,
}

impl PlanSpecFindingTool {
    /// The tool over one board.
    pub fn new(board: Arc<PlanBoard>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for PlanSpecFindingTool {
    fn name(&self) -> &str {
        "plan_spec_finding"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "plan_spec_finding",
            "Resolve one close-time spec drift finding. `fixed` is accepted only when the \
             finding's quoted text is gone from the capability's merged spec — add a \
             plan_update spec_edits Purpose edit that removes it first. `waived` needs a reason \
             of at least 10 characters. An open finding blocks the plan's close.",
            json!({
                "type": "object",
                "properties": {
                    "plan_id": {"type": "string"},
                    "finding_id": {"type": "string", "description": "The finding id, e.g. d1."},
                    "status": {
                        "type": "string",
                        "enum": ["fixed", "waived"],
                        "description": "fixed when the quoted text is gone from the merged spec; waived with a reason."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Why it is fixed or waived (at least 10 characters for waived)."
                    }
                },
                "required": ["plan_id", "finding_id", "status"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args: SpecFindingArgs = match parse_args(self.name(), args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let status = match args.status.trim() {
            "fixed" => FindingStatus::Fixed,
            "waived" => FindingStatus::Waived,
            other => {
                return ToolResult::error(format!(
                    "plan_spec_finding status must be 'fixed' or 'waived', not '{other}'"
                ))
            }
        };
        match self
            .board
            .resolve_spec_finding(&args.plan_id, &args.finding_id, status, &args.reason)
            .await
        {
            Ok(message) => ToolResult {
                success: true,
                output: message,
                data: None,
            },
            Err(e) => ToolResult::error(format!("plan_spec_finding failed: {e}")),
        }
    }
}

// ── plan_backfill_spec ────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct BackfillSpecArgs {
    plan_id: String,
    #[serde(default)]
    spec_deltas: Vec<Delta>,
    #[serde(default)]
    spec_edits: Vec<SpecEdit>,
}

/// `plan_backfill_spec` — record a closed plan's spec change after the fact.
pub struct PlanBackfillSpecTool {
    board: Arc<PlanBoard>,
    ledger: Arc<dyn TeamLedger>,
}

impl PlanBackfillSpecTool {
    /// The tool over one board and the ledger its merge commits come from.
    pub fn new(board: Arc<PlanBoard>, ledger: Arc<dyn TeamLedger>) -> Self {
        Self { board, ledger }
    }
}

#[async_trait]
impl Tool for PlanBackfillSpecTool {
    fn name(&self) -> &str {
        "plan_backfill_spec"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "plan_backfill_spec",
            "Record a CLOSED plan's spec change after the fact. Applies the deltas and prose edits \
             to the current specs under an archive folder marked '-backfill', writes History lines \
             that say 'backfilled <date>' and the plan's merge commits, and commits them as \
             'spec: backfill plan <id> <title>'. Use spec_hygiene to find the plans that owe one.",
            json!({
                "type": "object",
                "properties": {
                    "plan_id": {
                        "type": "string",
                        "description": "The id of a closed plan whose touched files belong to a capability whose spec never recorded it."
                    },
                    "spec_deltas": spec_deltas_schema(),
                    "spec_edits": spec_edits_schema()
                },
                "required": ["plan_id", "spec_deltas"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args: BackfillSpecArgs = match parse_args(self.name(), args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        if let Some(missing) = missing_why(&args.spec_deltas) {
            return ToolResult::error(missing);
        }
        let outcome = match self
            .board
            .backfill_spec(
                &args.plan_id,
                args.spec_deltas,
                args.spec_edits,
                self.ledger.as_ref(),
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(e) => return ToolResult::error(format!("plan_backfill_spec failed: {e}")),
        };
        let mut output = format!("Backfilled plan {} — spec changes:", args.plan_id);
        for line in &outcome.spec_changes {
            output.push_str(&format!("\n- {line}"));
        }
        output.push_str(&format!("\nArchive: {}", outcome.archive_dir));
        match outcome.spec_commit {
            Some(sha) => output.push_str(&format!(
                "\nSpec commit: {}",
                sha.chars().take(7).collect::<String>()
            )),
            None => output.push_str("\nNo spec commit (no git committer is wired)."),
        }
        ToolResult {
            success: true,
            output,
            data: None,
        }
    }
}

// ── spec_hygiene ──────────────────────────────────────────────────────────

/// `spec_hygiene` — the full OpenSpec hygiene report.
pub struct SpecHygieneTool {
    board: Arc<PlanBoard>,
}

impl SpecHygieneTool {
    /// The tool over one board.
    pub fn new(board: Arc<PlanBoard>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for SpecHygieneTool {
    fn name(&self) -> &str {
        "spec_hygiene"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "spec_hygiene",
            "The project's OpenSpec hygiene: source files owned by no capability, spec files left \
             uncommitted, open close-time drift findings, and closed plans that owe a backfill — \
             each with the exact remedy.",
            json!({"type": "object", "properties": {}}),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, _args: serde_json::Value) -> ToolResult {
        match self.board.hygiene().await {
            Ok(report) => ToolResult {
                success: true,
                output: report.render(),
                data: None,
            },
            Err(e) => ToolResult::error(format!("spec_hygiene failed: {e}")),
        }
    }
}

// ── spec_owners ───────────────────────────────────────────────────────────

/// How many paths one `spec_owners` call may look up.
const SPEC_OWNERS_MAX_PATHS: usize = 50;

/// The closing line of every `spec_owners` result: what a governing
/// capability obliges the plan to carry.
const SPEC_OWNERS_CLOSING: &str = "A plan whose steps touch a governed file needs a \
    spec_deltas entry for each such capability, or spec_impact {\"none\": true, \"reason\": \
    ...} when it changes none of their behaviour.";

#[derive(Debug, Deserialize)]
struct SpecOwnersArgs {
    #[serde(default)]
    paths: Vec<String>,
}

/// `spec_owners` — the capabilities whose governed files cover given paths.
pub struct SpecOwnersTool {
    board: Arc<PlanBoard>,
}

impl SpecOwnersTool {
    /// The tool over one board.
    pub fn new(board: Arc<PlanBoard>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for SpecOwnersTool {
    fn name(&self) -> &str {
        "spec_owners"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Workflow
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "spec_owners",
            "Which capabilities govern repo files (.coding/openspec/config.yaml `governed_files`), \
             one line per path, with `data` carrying the same matches. Run it before plan_create \
             on the files the plan's steps touch: a plan touching a governed file needs a \
             spec_deltas entry for each capability named here, or spec_impact none with a \
             reason. Read-only.",
            json!({
                "type": "object",
                "properties": {
                    "paths": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "maxItems": SPEC_OWNERS_MAX_PATHS,
                        "description": "Repo-relative file paths as the plan's steps name them, 1 to 50."
                    }
                },
                "required": ["paths"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args: SpecOwnersArgs = match parse_args(self.name(), args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let paths: Vec<String> = args
            .paths
            .into_iter()
            .map(|path| path.trim().replace('\\', "/"))
            .filter(|path| !path.is_empty())
            .collect();
        if paths.is_empty() || paths.len() > SPEC_OWNERS_MAX_PATHS {
            return ToolResult::error(format!(
                "spec_owners needs 1 to {SPEC_OWNERS_MAX_PATHS} paths; got {}",
                paths.len()
            ));
        }
        let owners = match self.board.spec_owners(&paths) {
            Ok(owners) => owners,
            Err(error) => return ToolResult::error(format!("spec_owners failed: {error}")),
        };
        let mut lines = Vec::new();
        let mut data = Vec::new();
        for (path, capabilities) in owners {
            lines.push(if capabilities.is_empty() {
                format!("{path} — not governed")
            } else {
                format!("{path} — governed by {}", capabilities.join(", "))
            });
            data.push(json!({"path": path, "capabilities": capabilities}));
        }
        lines.push(SPEC_OWNERS_CLOSING.to_string());
        ToolResult {
            success: true,
            output: lines.join("\n"),
            data: Some(json!({"paths": data})),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::app::backlog::{BacklogStatus, BacklogStore};
    use crate::app::team_ledger::fake::FakeLedger;
    use crate::app::team_ledger::OpenTask;

    fn board(dir: &std::path::Path) -> Arc<PlanBoard> {
        Arc::new(PlanBoard::new(dir.join("plans"), dir.join("reviews")))
    }

    async fn create(board: &Arc<PlanBoard>) -> String {
        let res = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Importer",
                "goal": "Fix the importer",
                "context": "Rows vanish on empty cells; keep the CLI flags.",
                "steps": ["Fix src/import.rs", "Test tests/import.rs"]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        res.data.unwrap()["id"].as_str().unwrap().to_string()
    }

    /// A `why` long enough for the plan tools' 40-character gate.
    const GOOD_WHY: &str = "Without this rule a malformed override file silently discards every \
        default, so a user loses settings they rely on; rejecting the whole file was the \
        alternative and it was too harsh.";

    /// A step that satisfies every spec check: 60+ words (step alone), a named test, and
    /// a done checklist (signatures dropped from the advisory).
    fn full_spec_step() -> String {
        let rule = "The loader keeps every existing default and rejects silently corrupt input. ";
        format!(
            "**Load the config** — edit src/config.rs: new `fn load(path: &Path) -> Result<Config>` \
             parses the file. Rule: a blank file is an error, not an empty config. The test \
             `load_rejects_empty` asserts the error. Done: `cargo test --lib config` is green. {}",
            rule.repeat(10)
        )
    }

    /// Write the OpenSpec config beside the plans folder a test board uses.
    fn write_openspec_config(dir: &std::path::Path, text: &str) {
        let openspec = dir.join("openspec");
        std::fs::create_dir_all(&openspec).unwrap();
        std::fs::write(openspec.join("config.yaml"), text).unwrap();
    }

    /// Two capabilities that both govern `src/app/plan_board.rs`, one of them
    /// also through a directory glob.
    const OWNERS_CONFIG: &str = "governed_files:\n  board:\n    - src/app/plan_board.rs\n  tools:\n    - src/app/plan_board.rs\n    - src/app/tool/**\n";

    /// The capabilities named by a `spec_owners` result's "governed by" lines.
    fn lookup_capabilities(output: &str) -> BTreeSet<String> {
        let mut caps = BTreeSet::new();
        for line in output.lines() {
            if let Some((_, rest)) = line.split_once(" — governed by ") {
                caps.extend(rest.split(", ").map(|cap| cap.trim().to_string()));
            }
        }
        caps
    }

    /// The capabilities the spec-impact refusal names.
    fn gate_capabilities(output: &str) -> BTreeSet<String> {
        let mut caps = BTreeSet::new();
        let mut rest = output;
        while let Some((_, tail)) = rest.split_once("governed by the '") {
            match tail.split_once('\'') {
                Some((capability, after)) => {
                    caps.insert(capability.to_string());
                    rest = after;
                }
                None => break,
            }
        }
        caps
    }

    #[tokio::test]
    async fn spec_owners_names_every_governing_capability() {
        let dir = tempfile::tempdir().unwrap();
        write_openspec_config(dir.path(), OWNERS_CONFIG);
        let res = SpecOwnersTool::new(board(dir.path()))
            .execute(json!({"paths": [
                "src/app/plan_board.rs",
                "src/app/tool/workflow/board.rs",
                "src/app/plan_drafts.rs"
            ]}))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output
                .contains("src/app/plan_board.rs — governed by board, tools"),
            "a file governed by two capabilities lists both: {}",
            res.output
        );
        assert!(
            res.output
                .contains("src/app/tool/workflow/board.rs — governed by tools"),
            "{}",
            res.output
        );
        assert!(
            res.output
                .contains("src/app/plan_drafts.rs — not governed"),
            "{}",
            res.output
        );
        assert!(res.output.ends_with(SPEC_OWNERS_CLOSING), "{}", res.output);
        let data = res.data.expect("the matches travel as data");
        assert_eq!(data["paths"][0]["path"], "src/app/plan_board.rs");
        assert_eq!(data["paths"][0]["capabilities"][0], "board");
        assert_eq!(data["paths"][0]["capabilities"][1], "tools");
        assert_eq!(data["paths"][2]["path"], "src/app/plan_drafts.rs");
        assert!(data["paths"][2]["capabilities"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn spec_owners_agrees_with_the_spec_impact_gate() {
        let dir = tempfile::tempdir().unwrap();
        write_openspec_config(dir.path(), OWNERS_CONFIG);
        let board = board(dir.path());
        let paths = [
            "src/app/plan_board.rs",
            "src/app/tool/workflow/board.rs",
            "src/app/plan_drafts.rs",
        ];
        let lookup = SpecOwnersTool::new(board.clone())
            .execute(json!({"paths": paths}))
            .await;
        assert!(lookup.success, "{}", lookup.output);
        let named = lookup_capabilities(&lookup.output);
        let expected: BTreeSet<String> = ["board", "tools"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(named, expected, "{}", lookup.output);

        let refused = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Board lookups",
                "goal": "Let a lead look up which capabilities govern its files",
                "context": "Why: the spec-impact gate refuses a plan that touches a governed file without a delta, after the whole plan was written. Verify: cargo test --lib board.",
                "steps": ["**Lookup** — add spec_owners over src/app/plan_board.rs and src/app/tool/workflow/board.rs, then run cargo test --lib board."]
            }))
            .await;
        assert!(!refused.success, "{}", refused.output);
        assert!(
            refused.output.contains("spec impact not covered"),
            "{}",
            refused.output
        );
        assert_eq!(
            gate_capabilities(&refused.output),
            named,
            "the refusal names exactly the capabilities the lookup named: {}",
            refused.output
        );
    }

    #[tokio::test]
    async fn plan_create_description_starts_with_the_checklist() {
        let dir = tempfile::tempdir().unwrap();
        let description = PlanCreateTool::new(board(dir.path())).schema().description;
        assert!(
            description
                .starts_with("Before sending: (1) every step names the file paths it touches;"),
            "{description}"
        );
        assert!(
            description.contains("run spec_owners on those files"),
            "{description}"
        );
        assert!(
            description.contains("run memory_search first"),
            "{description}"
        );
        assert!(
            description.contains("A refused plan is held as a draft: retry with draft_id"),
            "{description}"
        );
        assert!(
            !description.contains("REQUIRED when the steps touch"),
            "the checklist replaced the spec-deltas-REQUIRED sentence: {description}"
        );
        assert!(
            !description.contains("Every step must name the file path(s) it touches"),
            "the checklist replaced the path rule: {description}"
        );
    }

    #[tokio::test]
    async fn the_board_tools_create_update_show_and_list() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let id = create(&board).await;

        let res = PlanUpdateTool::new(board.clone())
            .execute(json!({"plan_id": id, "decision": "use serde", "add_steps": ["Docs"]}))
            .await;
        assert!(res.success, "{}", res.output);
        let shown = PlanShowTool::new(board.clone())
            .execute(json!({"plan_id": id}))
            .await;
        assert!(shown.output.contains("status: open"), "{}", shown.output);
        assert!(shown.output.contains("use serde"));
        assert!(shown.output.contains("3. Docs"));
        let listed = PlanListTool::new(board.clone()).execute(json!({})).await;
        assert!(listed.output.contains(&format!("{id} [open] \"Importer\"")));
        assert!(listed.output.contains("0/3 steps"));

        let bad = PlanCreateTool::new(board.clone())
            .execute(json!({"title": "T", "goal": "G", "context": "C", "steps": [], "kind": "x"}))
            .await;
        assert!(!bad.success);
        assert!(bad.output.contains("unknown kind"), "{}", bad.output);
        assert!(
            !PlanShowTool::new(board)
                .execute(json!({"plan_id": "nope"}))
                .await
                .success
        );
    }

    #[tokio::test]
    async fn create_notes_thin_steps_without_refusing() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let res = PlanCreateTool::new(board)
            .execute(json!({
                "title": "Importer",
                "goal": "Fix the importer",
                "context": "Rows vanish on empty cells; keep the CLI flags.",
                "steps": ["**One** — edit src/lib.rs"]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output
                .contains("Spec notes (advisory; nothing was refused)"),
            "{}",
            res.output
        );
        assert!(
            res.output.contains(
                "step 1: under 60 words, no tests named, no done checklist"
            ),
            "{}",
            res.output
        );
    }

    #[tokio::test]
    async fn a_refused_plan_is_held_and_resumed_by_draft_id() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let tool = PlanCreateTool::new(board.clone());
        let refused = tool
            .execute(json!({
                "title": "Importer",
                "goal": "Fix the importer",
                "context": "Rows vanish on empty cells; keep the CLI flags. Verify with cargo test --lib import.",
                "steps": ["Fix src/import.rs", "Test the importer"]
            }))
            .await;
        assert!(!refused.success, "{}", refused.output);
        assert!(
            refused.output.contains("names no file path"),
            "{}",
            refused.output
        );
        let id = refused
            .output
            .split("Held as draft ")
            .nth(1)
            .and_then(|tail| tail.split(':').next())
            .expect("the refusal names the held draft")
            .to_string();
        assert_eq!(id.len(), 8, "{}", refused.output);
        assert!(refused.output.contains("plus only the fields to change"));
        let path = dir
            .path()
            .join(crate::app::plan_drafts::DRAFTS_DIR)
            .join(format!("{id}.json"));
        assert!(path.is_file(), "a refusal holds the draft");

        // The retry patches the one step and sends nothing else.
        let retried = tool
            .execute(json!({
                "draft_id": id,
                "step_edits": [{"step": 2, "text": "Test tests/import.rs"}]
            }))
            .await;
        assert!(retried.success, "{}", retried.output);
        assert!(!path.exists(), "a successful create removes its draft");
        let created = retried.data.as_ref().unwrap()["id"].as_str().unwrap();
        let shown = PlanShowTool::new(board)
            .execute(json!({"plan_id": created}))
            .await;
        assert!(
            shown.output.contains("Test tests/import.rs"),
            "{}",
            shown.output
        );
    }

    /// Write a Markdown plan file into the drafts folder under a test
    /// board's project root; returns its project-relative path.
    fn write_plan_file(dir: &std::path::Path, name: &str, text: &str) -> String {
        let folder = dir.join(crate::app::plan_drafts::DRAFTS_DIR);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(name), text).unwrap();
        format!("{}/{name}", crate::app::plan_drafts::DRAFTS_DIR)
    }

    /// A plan file whose Context holds a `# ` line, and whose first step holds
    /// quotes, backticks and a fenced code block.
    const IMPORTER_PLAN_FILE: &str = r###"# Importer fix

## Goal
Fix the importer so empty cells keep their rows.

## Context
Rows vanish in `src/import.rs` when a cell is empty; keep the CLI flags.

# Findings
The importer drops "empty" cells.

## Steps
### Fix the importer
Edit src/import.rs so `read_row` keeps "blank" cells:

```rust
let kept = row.iter().map(|c| c.trim_matches('"')).collect::<Vec<_>>();
```

Done: cargo test --lib import.

### Test the importer
Add tests/import.rs with `blank_cells_keep_their_rows`.

## Interfaces
- `src/import.rs` exports `read_row` as `pub fn`.

## Acceptance scenarios
- A file with a blank cell imports every row.
"###;

    #[tokio::test]
    async fn plan_create_from_a_file_creates_the_plan() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let path = write_plan_file(dir.path(), "importer.md", IMPORTER_PLAN_FILE);

        let created = PlanCreateTool::new(board.clone())
            .execute(json!({"from_file": path}))
            .await;
        assert!(created.success, "{}", created.output);
        let id = created.data.as_ref().unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let plan = board.get(&id).unwrap();
        assert_eq!(
            plan.title, "Importer fix",
            "a `# ` line in Context is not the title"
        );
        assert_eq!(
            plan.goal,
            "Fix the importer so empty cells keep their rows."
        );
        assert!(
            plan.context.starts_with("Rows vanish in `src/import.rs`"),
            "{}",
            plan.context
        );
        assert!(
            plan.context.contains("# Findings") && plan.context.contains("drops \"empty\" cells"),
            "the `# ` line and its text stay in the context: {}",
            plan.context
        );
        assert_eq!(plan.steps.len(), 2, "{:?}", plan.steps);
        // The board joins a step's lines; quotes, backticks and the fenced
        // block come through unchanged.
        assert_eq!(
            plan.steps[0].text,
            "**Fix the importer** Edit src/import.rs so `read_row` keeps \"blank\" cells: \
             ```rust let kept = row.iter().map(|c| c.trim_matches('\"')).collect::<Vec<_>>(); \
             ``` Done: cargo test --lib import."
        );
        assert_eq!(
            plan.steps[1].text,
            "**Test the importer** Add tests/import.rs with `blank_cells_keep_their_rows`."
        );
        let markdown = board.read_markdown(&id).unwrap();
        assert!(
            markdown.contains("`src/import.rs` exports `read_row` as `pub fn`."),
            "{markdown}"
        );
        assert!(
            markdown.contains("A file with a blank cell imports every row."),
            "{markdown}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(&path)).unwrap(),
            IMPORTER_PLAN_FILE,
            "the file is never changed"
        );
    }

    #[tokio::test]
    async fn plan_create_refuses_a_file_outside_the_drafts_folder() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        std::fs::write(dir.path().join("plan.md"), IMPORTER_PLAN_FILE).unwrap();
        let refused = PlanCreateTool::new(board.clone())
            .execute(json!({"from_file": "plan.md"}))
            .await;
        assert!(!refused.success, "{}", refused.output);
        assert!(refused.output.contains("'plan.md'"), "{}", refused.output);
        assert!(
            refused.output.contains(".coding/tmp/plan-drafts"),
            "{}",
            refused.output
        );
        assert!(
            board.list().unwrap().is_empty(),
            "a refused path creates no plan"
        );
    }

    #[tokio::test]
    async fn plan_update_from_a_file_appends_steps_and_context() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let id = create(&board).await;
        let path = write_plan_file(
            dir.path(),
            "update.md",
            "## Context\nThe docs must say \"empty\" cells are kept.\n\n\
             ## Steps\n### Document it\nEdit docs/import.md with `keep_blank` and run `cargo test`.\n\n\
             ## Interfaces\n- `docs/import.md` is owned by the docs step.\n\n\
             ## Acceptance scenarios\n- The docs name the blank-cell rule.\n",
        );

        let updated = PlanUpdateTool::new(board.clone())
            .execute(json!({"plan_id": id, "from_file": path, "progress": "docs next"}))
            .await;
        assert!(updated.success, "{}", updated.output);
        let plan = board.get(&id).unwrap();
        assert_eq!(plan.steps.len(), 3, "{:?}", plan.steps);
        assert_eq!(
            plan.steps[2].text,
            "**Document it** Edit docs/import.md with `keep_blank` and run `cargo test`."
        );
        assert!(
            plan.context
                .contains("The docs must say \"empty\" cells are kept."),
            "{}",
            plan.context
        );
        let markdown = board.read_markdown(&id).unwrap();
        assert!(
            markdown.contains("`docs/import.md` is owned by the docs step."),
            "{markdown}"
        );
        assert!(
            markdown.contains("The docs name the blank-cell rule."),
            "{markdown}"
        );
        assert!(markdown.contains("docs next"), "{markdown}");

        // A title or goal cannot change through plan_update.
        let with_goal = write_plan_file(dir.path(), "goal.md", "## Goal\nChange it.\n");
        let refused = PlanUpdateTool::new(board)
            .execute(json!({"plan_id": id, "from_file": with_goal}))
            .await;
        assert!(!refused.success, "{}", refused.output);
        assert!(
            refused.output.contains("cannot change the title or goal"),
            "{}",
            refused.output
        );
    }

    #[tokio::test]
    async fn a_refused_file_plan_is_held_expanded() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let tool = PlanCreateTool::new(board.clone());
        let path = write_plan_file(
            dir.path(),
            "held.md",
            "# Importer\n\n## Goal\nFix the importer\n\n## Context\nRows vanish on empty cells; \
             keep the CLI flags. Verify with cargo test --lib import.\n\n## Steps\n\
             ### Fix it\nEdit src/import.rs.\n\n### Test it\nRun the importer tests.\n",
        );

        let refused = tool.execute(json!({"from_file": path.clone()})).await;
        assert!(!refused.success, "{}", refused.output);
        assert!(
            refused.output.contains("names no file path"),
            "{}",
            refused.output
        );
        let id = refused
            .output
            .split("Held as draft ")
            .nth(1)
            .and_then(|tail| tail.split(':').next())
            .expect("the refusal names the held draft")
            .to_string();
        let held_path = dir
            .path()
            .join(crate::app::plan_drafts::DRAFTS_DIR)
            .join(format!("{id}.json"));
        let held: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&held_path).unwrap()).unwrap();
        assert_eq!(held["title"], "Importer");
        assert_eq!(held["goal"], "Fix the importer");
        assert!(
            held["context"].as_str().unwrap().starts_with("Rows vanish"),
            "{held}"
        );
        assert_eq!(held["steps"].as_array().unwrap().len(), 2, "{held}");
        assert!(
            held.get("from_file").is_none(),
            "the draft holds fields, not the path: {held}"
        );

        // The retry needs no file: the draft holds the expanded plan.
        std::fs::remove_file(dir.path().join(&path)).unwrap();
        let retried = tool
            .execute(json!({
                "draft_id": id,
                "step_edits": [{"step": 2, "text": "Test tests/import.rs"}]
            }))
            .await;
        assert!(retried.success, "{}", retried.output);
        assert!(!held_path.exists(), "a successful create removes its draft");
        let created = retried.data.as_ref().unwrap()["id"].as_str().unwrap();
        let plan = board.get(created).unwrap();
        assert_eq!(plan.title, "Importer");
        assert_eq!(plan.steps[1].text, "Test tests/import.rs");
    }

    #[tokio::test]
    async fn create_with_a_full_spec_step_has_no_notes() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let step = full_spec_step();
        assert!(step.split_whitespace().count() >= 60, "{step}");
        let res = PlanCreateTool::new(board)
            .execute(json!({
                "title": "Config loader",
                "goal": "Load the config from disk",
                "context": "The loader keeps every default and rejects corrupt input; cargo test --lib config verifies it.",
                "steps": [step]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(!res.output.contains("Spec notes"), "{}", res.output);
    }

    /// A thin step (under 60 words combined) but the context has a test name and a done check — no notes for tests or done checklist.
    #[tokio::test]
    async fn context_detail_counts_for_spec_notes() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let res = PlanCreateTool::new(board)
            .execute(json!({
                "title": "Importer",
                "goal": "Fix the importer",
                "context": "Rows vanish on empty cells when they are blank. Add validation before parsing to prevent data loss. The test `validate_rows` in tests/import.rs checks for this; run `cargo test --lib import` to verify. Done checklist: build and verify no rows dropped.",
                "steps": ["**One** — edit src/lib.rs"]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        // Combined word count: step ~4 + context ~48 = ~52 < 60 → still notes for word count
        assert!(res.output.contains("under 60 words"), "{}", res.output);
        // But tests and done checklist are found in context, so those notes should be absent
        assert!(!res.output.contains("no tests named"), "{}", res.output);
        assert!(!res.output.contains("no done checklist"), "{}", res.output);
    }

    /// A thin step AND thin context still get all the advisory notes.
    #[tokio::test]
    async fn thin_step_and_thin_context_still_get_notes() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let res = PlanCreateTool::new(board)
            .execute(json!({
                "title": "Importer",
                "goal": "Fix the importer",
                "context": "Rows vanish on empty cells when they are blank. Add validation before parsing to prevent data loss.",
                "steps": ["**One** — edit src/lib.rs"]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output.contains("under 60 words"),
            "{}",
            res.output
        );
        assert!(
            res.output.contains("no tests named"),
            "{}",
            res.output
        );
        assert!(
            res.output.contains("no done checklist"),
            "{}",
            res.output
        );
    }

    #[tokio::test]
    async fn create_with_backlog_id_marks_the_item_done_with_the_plan() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let mut store = BacklogStore::open(dir.path().join("backlog.jsonl"));
        let added = store.add("Fix the importer".to_string(), Vec::new());

        let res = PlanCreateTool::new(board)
            .execute(json!({
                "title": "Importer",
                "goal": "Fix the importer",
                "context": "Rows vanish on empty cells; keep the CLI flags.",
                "steps": ["Fix src/import.rs"],
                "backlog_id": added.id
            }))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output.contains(&format!("Backlog item {} is done", added.id)),
            "{}",
            res.output
        );

        let item = BacklogStore::open(dir.path().join("backlog.jsonl"))
            .items()
            .into_iter()
            .find(|item| item.id == added.id)
            .unwrap();
        assert_eq!(item.status, BacklogStatus::Done);
        let plan_id = res.data.unwrap()["id"].as_str().unwrap().to_string();
        assert_eq!(item.plan_id.as_deref(), Some(plan_id.as_str()));
        assert_eq!(item.plan_title.as_deref(), Some("Importer"));
        assert_eq!(item.note.as_deref(), Some("planned as Importer"));
    }

    #[tokio::test]
    async fn an_unknown_backlog_id_warns_without_refusing() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let res = PlanCreateTool::new(board)
            .execute(json!({
                "title": "Importer",
                "goal": "Fix the importer",
                "context": "Rows vanish on empty cells; keep the CLI flags.",
                "steps": ["Fix src/import.rs"],
                "backlog_id": "no-such-item"
            }))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output
                .contains("Warning: backlog item no-such-item was not marked done"),
            "{}",
            res.output
        );
    }

    #[tokio::test]
    async fn no_code_steps_are_not_noted() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let res = PlanCreateTool::new(board)
            .execute(json!({
                "title": "Retry policy",
                "goal": "Pick the retry policy",
                "context": "Compare the retry policies in use; no source changes result from this.",
                "steps": ["no-code research — compare retry policies"]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(!res.output.contains("Spec notes"), "{}", res.output);
    }

    #[tokio::test]
    async fn add_steps_notes_thin_steps() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let res = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Config loader",
                "goal": "Load the config from disk",
                "context": "The loader keeps every default and rejects corrupt input; cargo test --lib config verifies it.",
                "steps": [full_spec_step()]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        let id = res.data.unwrap()["id"].as_str().unwrap().to_string();
        let res = PlanUpdateTool::new(board.clone())
            .execute(json!({"plan_id": id, "add_steps": ["**Two** — edit src/a.rs"]}))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output
                .contains("Spec notes (advisory; nothing was refused)"),
            "{}",
            res.output
        );
        assert!(res.output.contains("step 2:"), "{}", res.output);
        // An update that adds no steps notes nothing.
        let res = PlanUpdateTool::new(board)
            .execute(json!({"plan_id": id, "decision": "use serde"}))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(!res.output.contains("Spec notes"), "{}", res.output);
    }

    #[tokio::test]
    async fn acceptance_scenarios_flow_through_plan_create_update_and_show() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let res = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Importer",
                "goal": "Fix the importer",
                "context": "Rows vanish on empty cells; keep the CLI flags.",
                "steps": ["Fix src/import.rs"],
                "acceptance_scenarios": ["Importing a file with empty cells keeps every row."]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        let id = res.data.unwrap()["id"].as_str().unwrap().to_string();
        let res = PlanUpdateTool::new(board.clone())
            .execute(json!({
                "plan_id": id,
                "add_acceptance_scenarios": ["The CLI flags parse unchanged."],
                "progress": "parser fixed"
            }))
            .await;
        assert!(res.success, "{}", res.output);
        let shown = PlanShowTool::new(board)
            .execute(json!({"plan_id": id}))
            .await;
        assert!(
            shown.output.contains(
                "## Acceptance scenarios\n- Importing a file with empty cells keeps every row.\n- The CLI flags parse unchanged.\n"
            ),
            "{}",
            shown.output
        );
    }

    #[tokio::test]
    async fn create_and_update_tools_accept_custom_schema_sections() {
        let dir = tempfile::tempdir().unwrap();
        let openspec = dir.path().join("openspec");
        let templates = openspec.join("schemas/custom/templates");
        std::fs::create_dir_all(&templates).unwrap();
        for id in ["proposal", "research", "tasks"] {
            std::fs::write(templates.join(format!("{id}.md")), format!("# {id} template\n"))
                .unwrap();
        }
        std::fs::write(
            openspec.join("schemas/custom/schema.yaml"),
            "name: custom\nversion: 4\nartifacts:\n  - {id: proposal, generates: proposal.md, template: proposal.md, requires: [research]}\n  - {id: research, generates: research.md, template: research.md, instruction: Record evidence.}\n  - {id: tasks, generates: tasks.md, template: tasks.md, requires: [proposal]}\napply: {requires: [tasks], tracks: tasks.md}\n",
        )
        .unwrap();
        std::fs::write(
            openspec.join("config.yaml"),
            "schema: custom\nrules:\n  research: Cite the source.\n",
        )
        .unwrap();
        let board = board(dir.path());
        let missing = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Custom schema",
                "goal": "Carry research on the plan",
                "context": "Rows vanish on empty cells; src/import.rs drops them; verify with cargo test.",
                "steps": ["Fix src/import.rs and run cargo test"]
            }))
            .await;
        assert!(!missing.success);
        assert!(missing.output.contains("# research template"), "{}", missing.output);
        assert!(missing.output.contains("Cite the source."), "{}", missing.output);

        let created = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Custom schema",
                "goal": "Carry research on the plan",
                "context": "Rows vanish on empty cells; src/import.rs drops them; verify with cargo test.",
                "steps": ["Fix src/import.rs and run cargo test"],
                "sections": {"research": "Inspected src/import.rs."}
            }))
            .await;
        assert!(created.success, "{}", created.output);
        let data = created.data.unwrap();
        assert_eq!(data["schema"], "custom@4");
        assert_eq!(data["sections"]["research"], "Inspected src/import.rs.");
        let id = data["id"].as_str().unwrap().to_string();

        let updated = PlanUpdateTool::new(board.clone())
            .execute(json!({
                "plan_id": id,
                "sections": {"research": "Updated evidence from src/import.rs."},
                "progress": "research refined"
            }))
            .await;
        assert!(updated.success, "{}", updated.output);
        assert_eq!(
            updated.data.unwrap()["sections"]["research"],
            "Updated evidence from src/import.rs."
        );
    }

    #[tokio::test]
    async fn specced_capability_reminder_is_advisory_and_suppressed_by_a_delta() {
        let dir = tempfile::tempdir().unwrap();
        let spec_dir = dir.path().join("openspec").join("specs").join("config");
        std::fs::create_dir_all(&spec_dir).unwrap();
        std::fs::write(
            spec_dir.join("spec.md"),
            crate::openspec::Spec::new("config").render(),
        )
        .unwrap();
        std::fs::write(spec_dir.join(".mnemo.yaml"), "paths: ['src/**/*.rs']\n").unwrap();
        let board = board(dir.path());
        let tool = PlanCreateTool::new(board.clone());
        let res = tool
            .execute(json!({
                "title": "Config loader",
                "goal": "Keep configuration loading reliable",
                "context": "Why: malformed configuration must not silently discard defaults. Verify: cargo test --lib config.",
                "steps": [full_spec_step()]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        let reminder = "Spec reminder: this plan touches config (.coding/openspec/specs/config/spec.md) but changes none of its requirements.";
        assert!(res.output.contains(reminder), "{}", res.output);
        let id = res.data.as_ref().unwrap()["id"].as_str().unwrap().to_string();
        assert!(board.get(&id).is_ok());

        let updated = PlanUpdateTool::new(board.clone())
            .execute(json!({"plan_id": id, "decision": "keep defaults explicit"}))
            .await;
        assert!(updated.success, "{}", updated.output);
        assert!(updated.output.contains(reminder), "{}", updated.output);

        let with_delta = tool
            .execute(json!({
                "title": "Config spec change",
                "goal": "Specify configuration loading",
                "context": "Why: configuration behavior needs an explicit durable contract. Verify: cargo test --lib config.",
                "steps": [full_spec_step()],
                "spec_deltas": [{
                    "capability": "config",
                    "added": [{
                        "requirement": "Defaults survive",
                        "text": "The system SHALL preserve every default.",
                        "why": GOOD_WHY,
                        "scenarios": [{
                            "name": "Empty overrides",
                            "when": ["the override file is empty"],
                            "then": ["every default remains visible"],
                            "and": []
                        }]
                    }]
                }]
            }))
            .await;
        assert!(with_delta.success, "{}", with_delta.output);
        assert!(!with_delta.output.contains("Spec reminder"), "{}", with_delta.output);
        let data = with_delta.data.unwrap();
        assert_eq!(data["spec_deltas"][0]["capability"], "config");
    }

    #[tokio::test]
    async fn plan_create_refuses_a_delta_without_why() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let refusal = "spec delta for 'config': requirement 'Defaults survive' needs a `why` of at least 40 characters: the problem it solves and the alternatives rejected";
        for why in [None, Some("Too short.")] {
            let mut requirement = json!({
                "requirement": "Defaults survive",
                "text": "The system SHALL preserve every default.",
                "scenarios": [{
                    "name": "Empty overrides",
                    "when": ["the override file is empty"],
                    "then": ["every default remains visible"],
                    "and": []
                }]
            });
            if let Some(why) = why {
                requirement["why"] = json!(why);
            }
            let res = PlanCreateTool::new(board.clone())
                .execute(json!({
                    "title": "Config spec change",
                    "goal": "Specify configuration loading",
                    "context": "Why: configuration behavior needs an explicit durable contract. Verify: cargo test --lib config.",
                    "steps": [full_spec_step()],
                    "spec_deltas": [{"capability": "config", "added": [requirement]}]
                }))
                .await;
            assert!(!res.success, "{} {:?}", res.output, why);
            assert!(res.output.contains(refusal), "{} {:?}", res.output, why);
        }
        assert!(!dir.path().join("plans").exists(), "a refused plan writes nothing");
    }

    #[tokio::test]
    async fn plan_update_refuses_a_modified_requirement_without_why() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let id = create(&board).await;
        let res = PlanUpdateTool::new(board.clone())
            .execute(json!({
                "plan_id": id,
                "spec_deltas": [{
                    "capability": "config",
                    "modified": [{
                        "requirement": "Defaults survive",
                        "text": "The system SHALL preserve every default across restarts.",
                        "scenarios": [{
                            "name": "Empty overrides",
                            "when": ["the override file is empty"],
                            "then": ["every default remains visible"],
                            "and": []
                        }]
                    }]
                }]
            }))
            .await;
        assert!(!res.success, "{}", res.output);
        assert!(
            res.output.contains(
                "spec delta for 'config': requirement 'Defaults survive' needs a `why` of at least 40 characters"
            ),
            "{}",
            res.output
        );
        assert!(
            board.get(&id).unwrap().spec_deltas.is_empty(),
            "the refused delta was not recorded"
        );
    }

    #[tokio::test]
    async fn plan_update_spec_impact_exempts_added_steps() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("openspec")).unwrap();
        std::fs::write(
            dir.path().join("openspec/config.yaml"),
            "governed_files:\n  config:\n    - src/config.rs\n",
        )
        .unwrap();
        let board = board(dir.path());
        let id = create(&board).await;
        let step = "**Wire the loader** — call `load` from src/config.rs and run cargo test --lib config.";
        let refused = PlanUpdateTool::new(board.clone())
            .execute(json!({"plan_id": id, "add_steps": [step]}))
            .await;
        assert!(!refused.success, "{}", refused.output);
        assert!(
            refused.output.contains("governed by the 'config' capability"),
            "{}",
            refused.output
        );

        let reason = "Only wiring an existing loader; no specified behavior changes.";
        let exempt = PlanUpdateTool::new(board.clone())
            .execute(json!({
                "plan_id": id,
                "add_steps": [step],
                "spec_impact": {"none": true, "reason": reason}
            }))
            .await;
        assert!(exempt.success, "{}", exempt.output);
        let plan = board.get(&id).unwrap();
        assert_eq!(plan.steps.len(), 3, "the step was added");
        assert_eq!(plan.no_spec_impact.as_deref(), Some(reason));
        let text = std::fs::read_to_string(dir.path().join("plans").join(format!("{id}.md")))
            .unwrap();
        assert!(
            text.contains(&format!("no spec impact: {reason}")),
            "the declaration is recorded as a decision in the plan's Decisions: {text}"
        );
    }

    #[tokio::test]
    async fn plan_create_accepts_why_decisions_and_change() {
        let dir = tempfile::tempdir().unwrap();
        let spec_dir = dir.path().join("openspec").join("specs").join("config");
        std::fs::create_dir_all(&spec_dir).unwrap();
        std::fs::write(
            spec_dir.join("spec.md"),
            crate::openspec::Spec::new("config").render(),
        )
        .unwrap();
        let board = board(dir.path());
        let res = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Config spec change",
                "goal": "Specify configuration loading",
                "context": "Why: configuration behavior needs an explicit durable contract. Verify: cargo test --lib config.",
                "steps": [full_spec_step()],
                "spec_deltas": [{
                    "capability": "config",
                    "added": [{
                        "requirement": "Defaults survive",
                        "text": "The system SHALL preserve every default.",
                        "why": GOOD_WHY,
                        "decisions": ["Keep the defaults in code rather than in a shipped file."],
                        "change": "made the default-preservation rule explicit",
                        "scenarios": [{
                            "name": "Empty overrides",
                            "when": ["the override file is empty"],
                            "then": ["every default remains visible"],
                            "and": []
                        }]
                    }]
                }]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        let id = res.data.as_ref().unwrap()["id"].as_str().unwrap().to_string();
        let text = std::fs::read_to_string(dir.path().join("plans").join(format!("{id}.md")))
            .unwrap();
        assert!(text.contains("**Why:**"), "{text}");
        assert!(text.contains("**Decisions:**"), "{text}");
        assert!(
            text.contains("- Keep the defaults in code rather than in a shipped file."),
            "{text}"
        );
    }

    #[tokio::test]
    async fn plan_step_done_is_refused_while_the_step_has_open_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let id = create(&board).await;
        let ledger = Arc::new(FakeLedger::with_open(vec![OpenTask {
            worker_id: "w1abcdef".into(),
            name: "one".into(),
            status: "working".into(),
            step_index: Some(1),
        }]));
        let tool = PlanStepDoneTool::new(board.clone(), ledger.clone());
        let res = tool
            .execute(json!({"plan_id": id, "step": 2, "note": "did it"}))
            .await;
        assert!(!res.success);
        assert!(res.output.contains("w1abcdef (working)"), "{}", res.output);
        // The 1-based tool step maps to the ledger's 0-based step.
        assert_eq!(ledger.asked.lock().unwrap()[0], (id.clone(), Some(1)));
        assert!(!board.get(&id).unwrap().steps[1].done);

        // A numeric string works, and nothing is ticked on a refusal.
        let res = tool.execute(json!({"plan_id": id, "step": "1"})).await;
        assert!(!res.success);
        assert_eq!(ledger.asked.lock().unwrap()[1].1, Some(0));
        assert!(!board.get(&id).unwrap().steps[0].done);
    }

    #[tokio::test]
    async fn plan_show_abbreviates_done_steps_unless_full() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let open_step = full_spec_step().replace("**Load the config**", "**Save the config**");
        let res = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Config loader",
                "goal": "Load and save the configuration",
                "context": "Why: configuration needs an explicit loader. Verify: cargo test --lib config.",
                "steps": [full_spec_step(), open_step]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        let id = res.data.unwrap()["id"].as_str().unwrap().to_string();
        let done = PlanStepDoneTool::new(board.clone(), Arc::new(FakeLedger::passing()))
            .execute(json!({"plan_id": id, "step": 1}))
            .await;
        assert!(done.success, "{}", done.output);

        let show = PlanShowTool::new(board.clone());
        let short = show.execute(json!({"plan_id": id})).await;
        assert!(short.success, "{}", short.output);
        let full = show.execute(json!({"plan_id": id, "full": true})).await;
        assert!(full.success, "{}", full.output);

        // The done step keeps its header line only; the open step is whole.
        assert!(
            short.output.contains("- [x] 1. **Load the config**\n"),
            "{}",
            short.output
        );
        assert!(short.output.contains("- [ ] 2. **Save the config** — edit src/config.rs"), "{}", short.output);
        assert!(short.output.contains("full: true"), "{}", short.output);
        let rule = "The loader keeps every existing default";
        assert_eq!(short.output.matches(rule).count(), 10, "only the open step's text: {}", short.output);
        // `full` prints everything as before.
        assert_eq!(full.output.matches(rule).count(), 20, "{}", full.output);
        assert!(full.output.contains("- [x] 1. **Load the config** — edit src/config.rs"), "{}", full.output);
        // Size: the done step's body (over 800 chars) is gone from the default.
        assert!(
            short.output.len() + 800 < full.output.len(),
            "short {} vs full {}",
            short.output.len(),
            full.output.len()
        );
    }

    #[tokio::test]
    async fn plan_step_done_ticks_and_closes_the_finished_plan() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let id = create(&board).await;
        let tool = PlanStepDoneTool::new(board.clone(), Arc::new(FakeLedger::passing()));
        let res = tool
            .execute(json!({"plan_id": id, "step": 1, "note": "edited by the lead"}))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(res.output.contains("Still open"), "{}", res.output);
        assert!(res.output.contains("step 2 is not done"), "{}", res.output);

        let res = tool.execute(json!({"plan_id": id, "step": 2})).await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output.contains("Plan closed; review report:"),
            "{}",
            res.output
        );
        assert_eq!(board.get(&id).unwrap().status, BoardStatus::Closed);
        assert!(
            !tool
                .execute(json!({"plan_id": id, "step": 0}))
                .await
                .success
        );
    }

    fn close_evidence(
        merges: &[&str],
        docs_only: bool,
        lead_check_configured: bool,
    ) -> crate::app::team_ledger::CloseEvidence {
        crate::app::team_ledger::CloseEvidence {
            merges: merges.iter().map(|m| m.to_string()).collect(),
            docs_only,
            lead_check_configured,
        }
    }

    #[tokio::test]
    async fn plan_step_done_records_a_closing_verification_and_closes() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        board.set_external_lead_attached(true);
        let id = create(&board).await;
        board.tick(&id, 0, "done").unwrap();
        board.tick(&id, 1, "done").unwrap();
        let ledger = Arc::new(FakeLedger::with_evidence(close_evidence(
            &["m1"],
            false,
            false,
        )));
        let tool = PlanStepDoneTool::new(board.clone(), ledger);
        let text = "Ran the importer scenario end to end on the merged tree and saw every row land in order.";
        let res = tool
            .execute(json!({"plan_id": id, "closing_verification": text}))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output.contains("Closing verification recorded"),
            "{}",
            res.output
        );
        assert!(
            res.output.contains("Plan closed"),
            "{}",
            res.output
        );
        assert_eq!(board.get(&id).unwrap().status, BoardStatus::Closed);
    }

    #[tokio::test]
    async fn plan_step_done_needs_a_step_or_a_verification() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let id = create(&board).await;
        let tool = PlanStepDoneTool::new(board.clone(), Arc::new(FakeLedger::passing()));
        let res = tool.execute(json!({"plan_id": id})).await;
        assert!(!res.success, "{}", res.output);
        assert!(
            res.output
                .contains("needs step, closing_verification, or both"),
            "{}",
            res.output
        );
    }

    #[tokio::test]
    async fn plan_step_done_names_what_the_close_still_needs() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        board.set_external_lead_attached(true);
        let id = create(&board).await;
        board.tick(&id, 0, "done").unwrap();
        let ledger = Arc::new(FakeLedger::with_evidence(close_evidence(
            &["m1"],
            false,
            true,
        )));
        let tool = PlanStepDoneTool::new(board.clone(), ledger);
        let res = tool
            .execute(json!({"plan_id": id, "step": 2}))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output.contains("The plan cannot close yet"),
            "{}",
            res.output
        );
        assert!(
            res.output.contains("no closing verification is recorded"),
            "{}",
            res.output
        );
        assert!(
            res.output
                .contains("no passing lead check covers this plan's 1 merge(s) yet"),
            "{}",
            res.output
        );
        assert_eq!(board.get(&id).unwrap().status, BoardStatus::Open);
    }

    #[tokio::test]
    async fn a_refused_verification_ticks_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        board.set_external_lead_attached(true);
        let id = create(&board).await;
        let ledger = Arc::new(FakeLedger::with_evidence(close_evidence(
            &["m1"],
            false,
            false,
        )));
        let tool = PlanStepDoneTool::new(board.clone(), ledger);
        let res = tool
            .execute(json!({"plan_id": id, "step": 1, "closing_verification": "too short"}))
            .await;
        assert!(!res.success, "{}", res.output);
        assert!(
            res.output.contains("at least 40 characters"),
            "{}",
            res.output
        );
        assert!(!board.get(&id).unwrap().steps[0].done);
    }

    #[tokio::test]
    async fn plan_step_done_shows_the_close_nudge() {
        use crate::memory::{HashEmbedder, MemoryStore};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let board = Arc::new(
            PlanBoard::new(dir.path().join("plans"), dir.path().join("reviews"))
                .with_memory(store),
        );
        board.set_external_lead_attached(true);
        let id = create(&board).await;
        let tool = PlanStepDoneTool::new(board.clone(), Arc::new(FakeLedger::passing()));
        tool.execute(json!({"plan_id": id, "step": 1})).await;
        let res = tool.execute(json!({"plan_id": id, "step": 2})).await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output.contains("closed without a new durable record"),
            "{}",
            res.output
        );
    }

    /// A fresh epoch-seconds stamp — the narrow rider gates broad hits on
    /// recency, so a test record must look recent to production code.
    fn fresh_created_at() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    #[tokio::test]
    async fn plan_create_rides_only_the_typed_uncited_hits() {
        // Acceptance scenario of plan fb2770b8: a board plan_create whose
        // query matches a fresh PLAN: record and a DECISION: record returns a
        // RECALLED CONTEXT block listing the DECISION: only, at most three
        // lines (the board's rider is the narrow `plan_recall_block`).
        use crate::memory::{HashEmbedder, Memory, MemoryStore, MemoryStoreTrait, MemoryTier};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory(Arc::new(HashEmbedder::new())).unwrap());
        let created = fresh_created_at();
        store
            .write(Memory::new(
                MemoryTier::Semantic,
                "PLAN: kettle importer predecessor",
                "kettle importer rows vanish — a digest of the earlier plan",
                created,
            ))
            .await
            .unwrap();
        store
            .write(Memory::new(
                MemoryTier::Semantic,
                "DECISION: kettle importer keeps the CLI flags",
                "kettle importer rows vanish on empty cells; keep the CLI flags",
                created,
            ))
            .await
            .unwrap();
        let board = Arc::new(
            PlanBoard::new(dir.path().join("plans"), dir.path().join("reviews"))
                .with_memory(store),
        );

        let res = PlanCreateTool::new(board)
            .execute(json!({
                "title": "Kettle importer",
                "goal": "Fix the kettle importer rows",
                "context": "Rows vanish on empty cells; keep the CLI flags for the kettle importer.",
                "steps": ["Fix src/import.rs", "Test tests/import.rs"]
            }))
            .await;
        assert!(res.success, "{}", res.output);
        assert!(
            res.output.contains("RECALLED CONTEXT (1 hit(s))"),
            "only the DECISION rides: {}",
            res.output
        );
        assert!(
            res.output
                .contains("DECISION: kettle importer keeps the CLI flags"),
            "{}",
            res.output
        );
        assert!(
            !res.output.contains("predecessor"),
            "a PLAN record never rides: {}",
            res.output
        );
        assert!(
            res.output
                .lines()
                .filter(|line| line.starts_with("- ["))
                .count()
                <= 3,
            "at most three hit lines: {}",
            res.output
        );
    }

    #[tokio::test]
    async fn plan_step_done_reports_a_blocked_close_and_abandon_records_why() {
        let dir = tempfile::tempdir().unwrap();
        let board = board(dir.path());
        let id = create(&board).await;
        let tool = PlanStepDoneTool::new(
            board.clone(),
            Arc::new(FakeLedger::blocked(&["finding f1 is open"])),
        );
        tool.execute(json!({"plan_id": id, "step": 1})).await;
        let res = tool.execute(json!({"plan_id": id, "step": 2})).await;
        assert!(res.success);
        assert!(res.output.contains("cannot close yet"), "{}", res.output);
        assert!(res.output.contains("finding f1 is open"), "{}", res.output);
        assert_eq!(board.get(&id).unwrap().status, BoardStatus::Open);

        let abandon = PlanAbandonTool::new(board.clone());
        assert!(
            !abandon
                .execute(json!({"plan_id": id, "reason": " "}))
                .await
                .success
        );
        let res = abandon
            .execute(json!({"plan_id": id, "reason": "not needed"}))
            .await;
        assert!(res.success, "{}", res.output);
        assert_eq!(board.get(&id).unwrap().status, BoardStatus::Abandoned);
    }

    mod step6_tests {
        use super::*;

        /// Write the OpenSpec config beside the plans folder the test board
        /// uses (`dir/openspec/config.yaml`).
        fn write_config(dir: &std::path::Path, text: &str) {
            let openspec = dir.join("openspec");
            std::fs::create_dir_all(&openspec).unwrap();
            std::fs::write(openspec.join("config.yaml"), text).unwrap();
        }

        /// A step that edits the noise field under a configured source root.
        const NOISE_STEP: &str =
            "**Noise** — reshape crates/fg_sim/src/world/noise.rs and add dens_spawn_in_noise";

        #[tokio::test]
        async fn plan_create_warns_on_unowned_step_file() {
            let dir = tempfile::tempdir().unwrap();
            write_config(
                dir.path(),
                "source_roots:\n  - crates/*/src\ngoverned_files:\n  creatures:\n    - crates/fg_sim/src/world/creatures/**\n",
            );
            let creatures = dir
                .path()
                .join("openspec")
                .join("specs")
                .join("creatures");
            std::fs::create_dir_all(&creatures).unwrap();
            std::fs::write(
                creatures.join("spec.md"),
                crate::openspec::Spec::new("creatures").render(),
            )
            .unwrap();
            let board = board(dir.path());

            let res = PlanCreateTool::new(board.clone())
                .execute(json!({
                    "title": "Noise fields",
                    "goal": "Reshape the noise field",
                    "context": "Why: dens cluster in noise troughs. Verify: cargo test --lib noise.",
                    "steps": [NOISE_STEP]
                }))
                .await;
            assert!(res.success, "{}", res.output);
            assert!(
                res.output.contains(
                    "Ownership warning: crates/fg_sim/src/world/noise.rs is owned by no capability"
                ),
                "{}",
                res.output
            );
            assert!(
                res.output.contains("governed_files or ungoverned"),
                "{}",
                res.output
            );

            // The creature folder is owned through its directory glob, so a
            // step there draws no ownership warning.
            let owned = PlanCreateTool::new(board.clone())
                .execute(json!({
                    "title": "Den spawning",
                    "goal": "Spawn dens",
                    "context": "Why: dens need spawn points. Verify: cargo test --lib dens.",
                    "steps": ["**Dens** — edit crates/fg_sim/src/world/creatures/dens.rs"],
                    "spec_deltas": [{
                        "capability": "creatures",
                        "added": [{
                            "requirement": "Dens spawn",
                            "text": "The game SHALL spawn dens in noise troughs.",
                            "why": GOOD_WHY,
                            "scenarios": [{
                                "name": "Trough",
                                "when": ["a den is placed"],
                                "then": ["its cell is a noise trough"],
                                "and": []
                            }]
                        }]
                    }]
                }))
                .await;
            assert!(owned.success, "{}", owned.output);
            assert!(!owned.output.contains("Ownership warning"), "{}", owned.output);
        }

        #[tokio::test]
        async fn plan_create_refuses_unowned_file_in_strict_mode() {
            let dir = tempfile::tempdir().unwrap();
            write_config(
                dir.path(),
                "source_roots:\n  - crates/*/src\nstrict_ownership: true\n",
            );
            let board = board(dir.path());
            let res = PlanCreateTool::new(board.clone())
                .execute(json!({
                    "title": "Noise fields",
                    "goal": "Reshape the noise field",
                    "context": "Why: dens cluster in noise troughs. Verify: cargo test --lib noise.",
                    "steps": [NOISE_STEP]
                }))
                .await;
            assert!(!res.success, "{}", res.output);
            assert!(
                res.output.contains(
                    "ownership: crates/fg_sim/src/world/noise.rs is owned by no capability"
                ),
                "{}",
                res.output
            );
            assert!(res.output.contains("ungoverned"), "{}", res.output);
            assert!(
                !dir.path().join("plans").exists(),
                "a refused plan writes nothing"
            );

            // Marking the file deliberately ungoverned lifts the refusal.
            write_config(
                dir.path(),
                "source_roots:\n  - crates/*/src\nstrict_ownership: true\nungoverned:\n  - crates/fg_sim/src/world/noise.rs\n",
            );
            let res = PlanCreateTool::new(board.clone())
                .execute(json!({
                    "title": "Noise fields",
                    "goal": "Reshape the noise field",
                    "context": "Why: dens cluster in noise troughs. Verify: cargo test --lib noise.",
                    "steps": [NOISE_STEP]
                }))
                .await;
            assert!(res.success, "{}", res.output);
            assert!(!res.output.contains("Ownership warning"), "{}", res.output);
        }

        #[tokio::test]
        async fn plan_update_add_steps_warns_on_unowned_file() {
            let dir = tempfile::tempdir().unwrap();
            write_config(dir.path(), "source_roots:\n  - crates/*/src\n");
            let board = board(dir.path());
            let id = create(&board).await;
            let res = PlanUpdateTool::new(board.clone())
                .execute(json!({"plan_id": id, "add_steps": [NOISE_STEP]}))
                .await;
            assert!(res.success, "{}", res.output);
            assert!(
                res.output.contains(
                    "Ownership warning: crates/fg_sim/src/world/noise.rs is owned by no capability"
                ),
                "{}",
                res.output
            );

            // Strict mode refuses the added step and leaves the plan unchanged.
            write_config(
                dir.path(),
                "source_roots:\n  - crates/*/src\nstrict_ownership: true\n",
            );
            let steps_before = board.get(&id).unwrap().steps.len();
            let res = PlanUpdateTool::new(board.clone())
                .execute(json!({
                    "plan_id": id,
                    "add_steps": ["**More noise** — edit crates/fg_sim/src/world/noise2.rs"]
                }))
                .await;
            assert!(!res.success, "{}", res.output);
            assert!(
                res.output.contains("is owned by no capability"),
                "{}",
                res.output
            );
            assert_eq!(board.get(&id).unwrap().steps.len(), steps_before);
        }

        #[tokio::test]
        async fn plan_show_lists_spec_changes_in_plain_words() {
            let dir = tempfile::tempdir().unwrap();
            let spec_dir = dir.path().join("openspec").join("specs").join("config");
            std::fs::create_dir_all(&spec_dir).unwrap();
            std::fs::write(
                spec_dir.join("spec.md"),
                crate::openspec::Spec::new("config").render(),
            )
            .unwrap();
            let board = board(dir.path());
            let created = PlanCreateTool::new(board.clone())
                .execute(json!({
                    "title": "Config spec change",
                    "goal": "Specify configuration loading",
                    "context": "Why: configuration behavior needs an explicit durable contract. Verify: cargo test --lib config.",
                    "steps": [full_spec_step()],
                    "spec_deltas": [{
                        "capability": "config",
                        "added": [{
                            "requirement": "Defaults survive",
                            "text": "The system SHALL preserve every default.",
                            "why": GOOD_WHY,
                            "change": "defaults are explicit",
                            "scenarios": [{
                                "name": "Empty overrides",
                                "when": ["the override file is empty"],
                                "then": ["every default remains visible"],
                                "and": []
                            }]
                        }]
                    }],
                    "spec_edits": [{
                        "capability": "config",
                        "section": "Purpose",
                        "text": "Loads the configuration.",
                        "change": "purpose is current"
                    }]
                }))
                .await;
            assert!(created.success, "{}", created.output);
            let id = created.data.unwrap()["id"].as_str().unwrap().to_string();

            // The same requirement revised inside the plan: the show names the
            // earlier version the Decisions block will keep.
            let revised = PlanUpdateTool::new(board.clone())
                .execute(json!({
                    "plan_id": id,
                    "spec_deltas": [{
                        "capability": "config",
                        "modified": [{
                            "requirement": "Defaults survive",
                            "text": "The system SHALL preserve every default unless the file overrides it.",
                            "why": GOOD_WHY,
                            "change": "overrides win",
                            "revised_because": "the earlier rule ignored explicit overrides",
                            "scenarios": [{
                                "name": "Override wins",
                                "when": ["the override file sets a value"],
                                "then": ["that value replaces the default"],
                                "and": []
                            }]
                        }]
                    }]
                }))
                .await;
            assert!(revised.success, "{}", revised.output);

            let shown = PlanShowTool::new(board.clone())
                .execute(json!({"plan_id": id}))
                .await;
            assert!(shown.success, "{}", shown.output);
            assert!(
                shown.output.contains("## Spec changes in plain words"),
                "{}",
                shown.output
            );
            assert!(
                shown.output.contains(
                    "- config: added \"Defaults survive\" — overrides win (revised during plan, \
                     1 earlier version)"
                ),
                "{}",
                shown.output
            );
            assert!(
                shown
                    .output
                    .contains("- config: Purpose edited — purpose is current"),
                "{}",
                shown.output
            );
        }
    }

    /// A [`crate::app::openspec::commit::SpecCommitter`] that reports one
    /// uncommitted spec file and never touches git.
    struct PendingCommitter;

    #[async_trait]
    impl crate::app::openspec::commit::SpecCommitter for PendingCommitter {
        async fn commit(
            &self,
            _repo_root: &std::path::Path,
            _paths: &[String],
            _message: &str,
        ) -> Result<String, String> {
            Ok("abc1234".to_string())
        }

        async fn uncommitted(
            &self,
            _repo_root: &std::path::Path,
            _prefix: &str,
        ) -> Result<Vec<String>, String> {
            Ok(vec![".coding/openspec/specs/importer/spec.md".to_string()])
        }
    }

    #[tokio::test]
    async fn plan_list_warns_on_uncommitted_openspec_files() {
        let dir = tempfile::tempdir().unwrap();
        let board = Arc::new(
            PlanBoard::new(
                dir.path().join(".coding").join("plans"),
                dir.path().join(".coding").join("reviews"),
            )
            .with_committer(Arc::new(PendingCommitter)),
        );
        create(&board).await;
        let listed = PlanListTool::new(board).execute(json!({})).await;
        assert!(listed.success, "{}", listed.output);
        assert!(
            listed.output.contains(
                "Warning: 1 uncommitted file(s) under .coding/openspec — commit them (spec \
                 merges must be committed)."
            ),
            "{}",
            listed.output
        );
    }

    use crate::app::openspec::drift::{DriftInput, DriftItem, DriftKind, SpecDriftChecker};

    /// A drift checker that flags one Purpose sentence for every capability it
    /// is asked about, so a preview always has something to list.
    struct FlagDrift;

    #[async_trait]
    impl SpecDriftChecker for FlagDrift {
        async fn check(&self, input: &DriftInput) -> Result<Vec<DriftItem>, String> {
            Ok(vec![DriftItem {
                kind: DriftKind::StaleStatement,
                capability: input.capability.clone(),
                excerpt: "Monsters are not built yet.".to_string(),
                explanation: "the plan adds dens".to_string(),
            }])
        }
    }

    /// Write the monsters spec whose Purpose carries the sentence a dens plan
    /// contradicts (`dir/openspec`, which the test board treats as the repo).
    fn write_contradicted_spec(dir: &std::path::Path) {
        let folder = dir.join("openspec").join("specs").join("monsters");
        std::fs::create_dir_all(&folder).unwrap();
        let mut spec = crate::openspec::Spec::new("monsters");
        spec.replace_section("Purpose", "Monsters are not built yet.")
            .expect("set the purpose");
        std::fs::write(folder.join("spec.md"), spec.render()).unwrap();
    }

    /// The board over `dir` with [`FlagDrift`] wired as the drift checker.
    fn preview_board(dir: &std::path::Path) -> Arc<PlanBoard> {
        Arc::new(
            PlanBoard::new(dir.join("plans"), dir.join("reviews"))
                .with_drift_checker(Arc::new(FlagDrift)),
        )
    }

    /// The `monsters` delta both preview tests record.
    fn dens_delta() -> serde_json::Value {
        json!([{
            "capability": "monsters",
            "added": [{
                "requirement": "Dens",
                "text": "Monsters SHALL spawn in dens.",
                "why": GOOD_WHY,
                "change": "add the dens requirement",
                "scenarios": [{
                    "name": "A den spawns",
                    "when": ["a new world starts"],
                    "then": ["one den exists"],
                    "and": []
                }]
            }]
        }])
    }

    #[tokio::test]
    async fn plan_create_previews_a_contradicted_sentence_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        write_contradicted_spec(dir.path());
        let board = preview_board(dir.path());
        let created = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Dens",
                "goal": "Give monsters a home",
                "context": "Why dens: spawning needs one place to happen; the roster stays as it is.",
                "steps": ["**Add dens** — edit src/den.rs"],
                "spec_deltas": dens_delta()
            }))
            .await;
        assert!(created.success, "{}", created.output);
        assert!(
            created.output.contains(
                "Spec drift preview (advisory; the close gate blocks on these): 1 item(s)"
            ),
            "{}",
            created.output
        );
        // The heuristic pass names the stale sentence; the wired checker's
        // duplicate (same kind and excerpt) is dropped behind it.
        assert!(
            created.output.contains(
                "monsters (stale statement): \"Monsters are not built yet.\" — "
            ),
            "{}",
            created.output
        );
        assert!(
            created.output.contains(
                "Fix them now with plan_update spec_edits or a modified requirement; the close \
                 checks again."
            ),
            "{}",
            created.output
        );
        // The preview records nothing. The plan is created either way.
        let id = created.data.unwrap()["id"].as_str().unwrap().to_string();
        let plan = board.get(&id).unwrap();
        assert_eq!(plan.status, BoardStatus::Open);
        assert!(
            plan.spec_findings.is_empty(),
            "the preview never records a finding: {:?}",
            plan.spec_findings
        );
        let raw = std::fs::read_to_string(dir.path().join("plans").join("board.json")).unwrap();
        assert!(!raw.contains("spec_findings"), "{raw}");
        assert!(!raw.contains("drift_hash"), "{raw}");
    }

    #[tokio::test]
    async fn plan_update_previews_only_when_spec_changes_were_sent() {
        let dir = tempfile::tempdir().unwrap();
        write_contradicted_spec(dir.path());
        let board = preview_board(dir.path());
        let created = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Dens",
                "goal": "Give monsters a home",
                "context": "Why dens: spawning needs one place to happen; the roster stays as it is.",
                "steps": ["**Add dens** — edit src/den.rs"]
            }))
            .await;
        assert!(created.success, "{}", created.output);
        assert!(
            !created.output.contains("Spec drift preview"),
            "{}\n",
            created.output
        );
        let id = created.data.unwrap()["id"].as_str().unwrap().to_string();

        // A progress note alone costs no drift pass.
        let progress = PlanUpdateTool::new(board.clone())
            .execute(json!({"plan_id": id, "progress": "started on src/den.rs"}))
            .await;
        assert!(progress.success, "{}", progress.output);
        assert!(
            !progress.output.contains("Spec drift preview"),
            "{}",
            progress.output
        );

        // Recording spec changes does.
        let recorded = PlanUpdateTool::new(board.clone())
            .execute(json!({"plan_id": id, "spec_deltas": dens_delta()}))
            .await;
        assert!(recorded.success, "{}", recorded.output);
        assert!(
            recorded.output.contains(
                "Spec drift preview (advisory; the close gate blocks on these): 1 item(s)"
            ),
            "{}",
            recorded.output
        );
        assert!(
            recorded.output.contains("monsters (stale statement): \"Monsters are not built yet.\""),
            "{}",
            recorded.output
        );
        let raw = std::fs::read_to_string(dir.path().join("plans").join("board.json")).unwrap();
        assert!(!raw.contains("spec_findings"), "{raw}");
    }

    /// A drift checker slower than the test: a tool that waited for it would
    /// never return.
    struct SleepyDrift;

    #[async_trait]
    impl SpecDriftChecker for SleepyDrift {
        async fn check(&self, _input: &DriftInput) -> Result<Vec<DriftItem>, String> {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            Ok(Vec::new())
        }
    }

    /// A notice sink that throws the notice away.
    struct DiscardNotices;

    #[async_trait]
    impl crate::app::plan_board::DriftNoticeSink for DiscardNotices {
        async fn notice(&self, _key: String, _text: String) {}
    }

    #[tokio::test]
    async fn plan_update_returns_before_a_slow_background_preview() {
        let dir = tempfile::tempdir().unwrap();
        write_contradicted_spec(dir.path());
        let board = Arc::new(
            PlanBoard::new(dir.path().join("plans"), dir.path().join("reviews"))
                .with_drift_checker(Arc::new(SleepyDrift))
                .with_drift_notice(Arc::new(DiscardNotices)),
        );
        let created = PlanCreateTool::new(board.clone())
            .execute(json!({
                "title": "Dens",
                "goal": "Give monsters a home",
                "context": "Why dens: spawning needs one place to happen; the roster stays as it is.",
                "steps": ["**Add dens** — edit src/den.rs"]
            }))
            .await;
        assert!(created.success, "{}", created.output);
        let id = created.data.unwrap()["id"].as_str().unwrap().to_string();

        let recorded = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            PlanUpdateTool::new(board.clone())
                .execute(json!({"plan_id": id, "spec_deltas": dens_delta()})),
        )
        .await
        .expect("plan_update does not wait for the drift model");
        assert!(recorded.success, "{}", recorded.output);
        assert!(
            recorded.output.contains(
                "Spec drift preview: checking the touched specs in the background; a notice \
                 follows only if it finds a contradiction or a spec does not finish."
            ),
            "{}",
            recorded.output
        );
        assert!(
            !recorded.output.contains("Spec drift preview (advisory"),
            "{}",
            recorded.output
        );
        // The spec changes are recorded; only the advisory moved off the path.
        assert_eq!(board.get(&id).unwrap().spec_deltas.len(), 1);
    }
}

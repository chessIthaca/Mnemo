// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Prepare and write the OpenSpec changes archived by a closing board plan.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_norway::Value;

use super::schema::ResolvedSchema;
use crate::app::workflow::PlanFile;
use crate::openspec::{
    apply_recorded, consolidate_revisions, summary_lines, Delta, Provenance, Requirement, Spec,
};

/// The requirement deltas and prose edits one close applies.
///
/// Deltas apply first, edits after them; both are empty only when the plan
/// changed no spec at all.
pub(crate) struct SpecChanges<'a> {
    /// Requirement changes of the plan, in the order it recorded them.
    pub deltas: &'a [Delta],
    /// Whole-section prose replacements, applied after the deltas.
    pub edits: &'a [SpecEdit],
    /// Spec files a worker changed by hand, declared line by line in the plan
    /// step that changed them (decision D8). They change no body here: the
    /// hand edit is already in the branch, and only the History line remains.
    pub declared: &'a [DeclaredSpecEdit],
}

/// One prose section a plan replaces, with the one-line note that records why.
///
/// Carried on the plan (never edited by hand), applied at close after the
/// requirement deltas, and archived as the section's old body plus its new
/// text. `Requirements`, `History` and `Removed Requirements` are refused:
/// those change through deltas, not through a section replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecEdit {
    /// The capability whose `specs/<capability>/spec.md` holds the section.
    pub capability: String,
    /// `Purpose` or the title of another `##` section (case-sensitive, with
    /// a case-only mismatch of an existing title reported as an error).
    pub section: String,
    /// The section's new body.
    pub text: String,
    /// One-line note recorded in the spec-level History summary.
    pub change: String,
}

/// A spec file a worker changed by hand, declared in the plan step that
/// changed it, with the note the merge gate recorded for it.
///
/// The close changes nothing in that spec's body — the hand edit is already in
/// the merged branch — but the note joins the capability's spec-level History
/// line, so the edit keeps the plan, date and archive link every other spec
/// change gets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredSpecEdit {
    /// The plan step that declared the edit, 1-based as the lead sees it.
    pub step: usize,
    /// The capability whose `specs/<capability>/spec.md` was edited by hand.
    pub capability: String,
    /// The declaration's one-line note, as it appeared after the dash.
    pub note: String,
}

/// One file whose complete contents are ready to be written.
struct PreparedWrite {
    path: PathBuf,
    contents: String,
}

/// A fully validated close: every delta applied and every archive file rendered.
///
/// Nothing touches the filesystem until [`write`](Self::write), so a conflict in
/// any capability leaves all current-state specs and the archive untouched.
pub(crate) struct PreparedOpenSpecClose {
    writes: Vec<PreparedWrite>,
    /// The archive marker, written last: its presence on disk means every
    /// spec and archive file of this close was already written.
    marker: Option<PreparedWrite>,
    /// Per touched capability: its name, the on-disk text before this plan's
    /// changes (empty for a capability the plan creates), the exact
    /// `spec.md` text this close writes (History included) and the
    /// plain-words change lines. The close hands this to the drift pass.
    pub(crate) merged: Vec<MergedSpec>,
}

/// One capability's before/after text and plain-words change lines.
pub(crate) type MergedSpec = (String, String, String, Vec<String>);

impl PreparedOpenSpecClose {
    /// Write the staged current-state specs and archive files, then the marker
    /// last — a retried close sees the marker and skips re-applying the deltas.
    /// Returns every path written, the marker included, so the close can commit
    /// exactly those files.
    pub(crate) fn write(self) -> Result<Vec<PathBuf>, String> {
        let mut written = Vec::new();
        for file in self.writes {
            written.push(write_one(file)?);
        }
        if let Some(marker) = self.marker {
            written.push(write_one(marker)?);
        }
        Ok(written)
    }
}

/// Write one staged file, creating its folder first; returns its path.
fn write_one(file: PreparedWrite) -> Result<PathBuf, String> {
    if let Some(parent) = file.path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "could not create OpenSpec folder '{}': {error}",
                parent.display()
            )
        })?;
    }
    std::fs::write(&file.path, file.contents).map_err(|error| {
        format!(
            "could not write OpenSpec file '{}': {error}",
            file.path.display()
        )
    })?;
    Ok(file.path)
}

#[derive(Serialize)]
struct ArchiveMetadata<'a> {
    schema: &'a str,
    mnemo_plan: &'a str,
    /// The date a backfill wrote this archive, when it was one. A close's
    /// marker carries no such key, which is what [`already_archived`] keys on.
    #[serde(skip_serializing_if = "Option::is_none")]
    backfilled: Option<&'a str>,
    /// The plan's merge commits, named by a backfill's marker.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    merge_commits: Vec<String>,
}

/// How a prepare call differs from a normal close.
///
/// A backfill (decision D9) records a closed plan's spec change after the fact:
/// it writes the same files under a `-backfill` folder and says so in every
/// History line and in the archive marker.
struct ArchiveMode {
    /// The date the archive folder is dated with: the close's date, or the
    /// date a backfill ran.
    date: String,
    /// True when this archive records a closed plan's change after the fact.
    backfilled: bool,
    /// The plan's merge commits, named in a backfill's History note.
    merge_commits: Vec<String>,
}

impl ArchiveMode {
    /// A close's mode.
    fn close(date: &str) -> Self {
        Self {
            date: date.to_string(),
            backfilled: false,
            merge_commits: Vec::new(),
        }
    }

    /// A backfill's mode.
    fn backfill(date: &str, merge_commits: &[String]) -> Self {
        Self {
            date: date.to_string(),
            backfilled: true,
            merge_commits: merge_commits.to_vec(),
        }
    }

    /// The `backfilled <date>; merged in <shas>` note a backfill puts in front
    /// of every requirement change line.
    fn note_prefix(&self) -> Option<String> {
        if !self.backfilled {
            return None;
        }
        Some(format!(
            "backfilled {}; merged in {}",
            self.date,
            format_merge_commits(&self.merge_commits)
        ))
    }

    /// The delta as the close records it: a backfill prefixes the change note
    /// of every added and modified requirement, so the requirement's History
    /// line says the change was recovered after the plan had closed. The
    /// archive keeps the delta exactly as the plan recorded it.
    fn recorded(&self, delta: &Delta) -> Delta {
        let Some(prefix) = self.note_prefix() else {
            return delta.clone();
        };
        let prefix_requirement = |requirement: &Requirement| {
            let mut requirement = requirement.clone();
            let change = requirement.change.trim();
            requirement.change = if change.is_empty() {
                prefix.clone()
            } else {
                format!("{prefix} — {change}")
            };
            requirement
        };
        Delta {
            capability: delta.capability.clone(),
            added: delta.added.iter().map(prefix_requirement).collect(),
            modified: delta.modified.iter().map(prefix_requirement).collect(),
            removed: delta.removed.clone(),
            renamed: delta.renamed.clone(),
        }
    }

    /// The spec-level History summary, marked as a backfill when this is one.
    fn summary(&self, changes: &[String]) -> String {
        let plain = changes.join("; ");
        if !self.backfilled {
            return plain;
        }
        if plain.is_empty() {
            format!("backfilled {}", self.date)
        } else {
            format!("backfilled {}: {plain}", self.date)
        }
    }
}

/// Apply a plan's deltas in order and render its schema's archive in memory.
pub(crate) fn prepare_close(
    openspec_dir: &Path,
    plan_id: &str,
    plan: &PlanFile,
    resolved: &ResolvedSchema,
    changes: SpecChanges<'_>,
    sections: &BTreeMap<String, String>,
    date: &str,
) -> Result<PreparedOpenSpecClose, String> {
    prepare(
        openspec_dir,
        plan_id,
        plan,
        resolved,
        changes,
        sections,
        &ArchiveMode::close(date),
    )
}

/// Prepare a closed plan's spec change as a backfill (decision D9).
///
/// Same validation and archive files as a close, with three differences: the
/// archive folder ends in `-backfill`, every requirement History line and the
/// spec-level summary say `backfilled <date>` and name the plan's merge
/// commits, and the marker carries the backfill date so it never satisfies
/// [`already_archived`] for a retried close.
pub(crate) fn prepare_backfill(
    openspec_dir: &Path,
    plan_id: &str,
    plan: &PlanFile,
    resolved: &ResolvedSchema,
    changes: SpecChanges<'_>,
    merge_commits: &[String],
    date: &str,
) -> Result<PreparedOpenSpecClose, String> {
    let sections = BTreeMap::new();
    prepare(
        openspec_dir,
        plan_id,
        plan,
        resolved,
        changes,
        &sections,
        &ArchiveMode::backfill(date, merge_commits),
    )
}

/// A close and a backfill share every step but the markers they leave.
fn prepare(
    openspec_dir: &Path,
    plan_id: &str,
    plan: &PlanFile,
    resolved: &ResolvedSchema,
    changes: SpecChanges<'_>,
    sections: &BTreeMap<String, String>,
    mode: &ArchiveMode,
) -> Result<PreparedOpenSpecClose, String> {
    let date = mode.date.as_str();
    let deltas = changes.deltas;
    let edits = changes.edits;
    let declared = changes.declared;
    if deltas.is_empty() && edits.is_empty() && declared.is_empty() {
        return Ok(PreparedOpenSpecClose {
            writes: Vec::new(),
            marker: None,
            merged: Vec::new(),
        });
    }
    // Several deltas of one plan that touch the same requirement become one
    // change: the first operation wins, the last text applies, and every
    // rejected version lands in the requirement's Decisions block.
    let (deltas, _superseded) = consolidate_revisions(deltas, plan_id);

    let specs_dir = openspec_dir.join("specs");
    let archive_folder = if mode.backfilled {
        backfill_folder_name(plan_id, &plan.title, date)
    } else {
        format!("{date}-{}", archive_slug(plan_id, &plan.title))
    };
    let archive_dir = openspec_dir.join("changes").join("archive").join(archive_folder);
    // Every History line of this close links to the same archive folder, and
    // the link is relative to the capability's `specs/<capability>/spec.md`.
    let provenance = Provenance {
        date: date.to_string(),
        plan_id: plan_id.to_string(),
        plan_title: plan.title.clone(),
        archive_link: format!(
            "../../changes/archive/{}/",
            archive_dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        ),
    };
    let mut specs: BTreeMap<String, Spec> = BTreeMap::new();
    // The on-disk text each capability had before this plan touched it, and
    // whether its spec-level History already names this plan (a retried close
    // must not append the line twice).
    let mut before: BTreeMap<String, String> = BTreeMap::new();
    let mut history_recorded: BTreeMap<String, bool> = BTreeMap::new();
    let mut archived_deltas: BTreeMap<String, Delta> = BTreeMap::new();
    // The pre-change requirements of each capability, in the order their first
    // snapshot was taken, for the archive's `previous.md`.
    let mut replaced: BTreeMap<String, Vec<Requirement>> = BTreeMap::new();
    let mut recorded: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for delta in deltas {
        validate_capability(&delta.capability)?;
        let capability = delta.capability.clone();
        let current = match specs.get(&capability) {
            Some(spec) => Some(spec.clone()),
            None => {
                let loaded = load_current_spec(&specs_dir, &capability)?;
                before.insert(
                    capability.clone(),
                    loaded.as_ref().map(Spec::render).unwrap_or_default(),
                );
                history_recorded.insert(capability.clone(), names_plan(loaded.as_ref(), plan_id));
                loaded
            }
        };
        let (merged, previous) = apply_recorded(current.as_ref(), &mode.recorded(&delta), &provenance)
            .map_err(|error| {
                format!(
                    "cannot close plan {plan_id}: OpenSpec delta for capability '{capability}' no longer applies: {error}. Fix the plan's spec changes with plan_update, then retry the close."
                )
            },
        )?;
        specs.insert(capability.clone(), merged);
        let names = recorded.entry(capability.clone()).or_default();
        let blocks = replaced.entry(capability.clone()).or_default();
        for requirement in previous {
            if names.insert(requirement.name.clone()) {
                blocks.push(requirement);
            }
        }
        archived_deltas
            .entry(capability.clone())
            .and_modify(|combined| extend_delta(combined, &delta))
            .or_insert_with(|| delta.clone());
    }

    // Prose edits apply after the requirement deltas, replacing a whole
    // section body. A missing section is created; its old body (when it had
    // one) is archived so the History link leads to the exact text replaced.
    let mut archived_edits: BTreeMap<String, Vec<SpecEdit>> = BTreeMap::new();
    let mut archived_sections: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for edit in edits {
        validate_capability(&edit.capability)?;
        let capability = edit.capability.clone();
        let current = match specs.get(&capability) {
            Some(spec) => Some(spec.clone()),
            None => {
                let loaded = load_current_spec(&specs_dir, &capability)?;
                before.insert(
                    capability.clone(),
                    loaded.as_ref().map(Spec::render).unwrap_or_default(),
                );
                history_recorded.insert(capability.clone(), names_plan(loaded.as_ref(), plan_id));
                loaded
            }
        };
        let Some(mut merged) = current else {
            return Err(format!(
                "cannot close plan {plan_id}: the spec edit for capability '{capability}' \
                 names no spec at .coding/openspec/specs/{capability}/spec.md and the plan \
                 adds no requirement that creates it"
            ));
        };
        let old = merged
            .replace_section(&edit.section, &edit.text)
            .map_err(|error| {
                format!(
                    "cannot close plan {plan_id}: the spec edit of capability '{capability}' \
                     for section '{}' is refused: {error}",
                    edit.section
                )
            })?;
        specs.insert(capability.clone(), merged);
        archived_edits
            .entry(capability.clone())
            .or_default()
            .push(edit.clone());
        if let Some(old) = old {
            archived_sections
                .entry(capability)
                .or_default()
                .push((edit.section.clone(), old));
        }
    }

    // A worker that edited a spec file by hand may only merge when its plan
    // step declared the edit (decision D8); the declaration reached the plan
    // through the merge gate. The body stays exactly as the worker wrote it —
    // only the capability joins this close, so its History line records the
    // edit with the plan, the date and the archive link.
    let mut declared_changes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for declared_edit in declared {
        validate_capability(&declared_edit.capability)?;
        let capability = declared_edit.capability.clone();
        if !specs.contains_key(&capability) {
            let loaded = load_current_spec(&specs_dir, &capability)?;
            let Some(spec) = loaded else {
                return Err(format!(
                    "cannot close plan {plan_id}: the declared spec edit of capability \
                     '{capability}' names no spec at .coding/openspec/specs/{capability}/spec.md"
                ));
            };
            before.insert(capability.clone(), spec.render());
            history_recorded.insert(capability.clone(), names_plan(Some(&spec), plan_id));
            specs.insert(capability.clone(), spec);
        }
        declared_changes
            .entry(capability)
            .or_default()
            .push(format!(
                "prose edited in step {} — {}",
                declared_edit.step, declared_edit.note
            ));
    }

    // A schema that does not archive the specs artifact archives no delta
    // spec.md either, so it gets no previous.md: both answer to the same flag.
    let archives_specs = resolved
        .schema
        .artifacts
        .iter()
        .any(|artifact| artifact.id == "specs");
    let mut archive_files = Vec::new();
    for artifact in &resolved.schema.artifacts {
        if artifact.id == "specs" {
            for (capability, delta) in &archived_deltas {
                archive_files.push(PreparedWrite {
                    path: archive_dir.join("specs").join(capability).join("spec.md"),
                    contents: render_delta(delta),
                });
            }
            for (capability, edits) in &archived_edits {
                archive_files.push(PreparedWrite {
                    path: archive_dir.join("specs").join(capability).join("edits.md"),
                    contents: render_edits(capability, plan_id, edits),
                });
            }
            continue;
        }
        let contents = match artifact.id.as_str() {
            "proposal" => render_proposal(plan),
            "design" => render_design(plan),
            "tasks" => render_tasks(plan),
            _ => sections
                .get(&artifact.id)
                .map(|text| with_final_newline(text))
                .unwrap_or_default(),
        };
        archive_files.push(PreparedWrite {
            path: archive_dir.join(&artifact.generates),
            contents,
        });
    }
    // Each History line links to this folder, so every revision's old text
    // stays recoverable: the pre-change blocks of this plan, one file per
    // capability that modified, removed or renamed a requirement.
    let mut archived_bodies: BTreeSet<&String> = replaced.keys().collect();
    archived_bodies.extend(archived_sections.keys());
    for capability in archived_bodies {
        if !archives_specs {
            continue;
        }
        let previous = replaced
            .get(capability)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let edited = archived_sections
            .get(capability)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if previous.is_empty() && edited.is_empty() {
            continue;
        }
        archive_files.push(PreparedWrite {
            path: archive_dir.join("specs").join(capability).join("previous.md"),
            contents: render_previous(capability, plan_id, previous, edited),
        });
    }
    let marker = serde_norway::to_string(&ArchiveMetadata {
        schema: &resolved.schema.name,
        mnemo_plan: plan_id,
        backfilled: mode.backfilled.then_some(date),
        merge_commits: mode.merge_commits.clone(),
    })
    .map_err(|error| format!("could not render OpenSpec archive metadata: {error}"))?;

    // Archive files first, live specs after. A crash between the two then
    // leaves the old spec.md in place, so a retried close applies the delta
    // again and the archive still gets its snapshot; the other order loses
    // previous.md, because the retry's idempotence guards skip it.
    let mut writes = archive_files;
    let mut merged = Vec::new();
    for (capability, mut spec) in specs {
        let mut changes: Vec<String> = archived_deltas
            .get(&capability)
            .map(|delta| summary_lines(std::slice::from_ref(delta)))
            .unwrap_or_default();
        if let Some(edits) = archived_edits.get(&capability) {
            for edit in edits {
                changes.push(format!("{}: {}", edit.section, edit.change));
            }
        }
        if let Some(declared) = declared_changes.get(&capability) {
            changes.extend(declared.iter().cloned());
        }
        // One spec-level History line per plan, for requirement, prose, table
        // and open-question changes alike. A retried close that already wrote
        // it keeps its single line; a backfill marks the line as recovered
        // after the fact (decision D9).
        if !history_recorded.get(&capability).copied().unwrap_or(false) {
            spec.append_history(&format!(
                "- {} · plan {} \"{}\" · {} · [change]({})",
                provenance.date,
                provenance.plan_id,
                provenance.plan_title,
                mode.summary(&changes),
                provenance.archive_link
            ));
        }
        let after = spec.render();
        merged.push((
            capability.clone(),
            before.get(&capability).cloned().unwrap_or_default(),
            after.clone(),
            changes,
        ));
        writes.push(PreparedWrite {
            path: specs_dir.join(&capability).join("spec.md"),
            contents: after,
        });
    }
    Ok(PreparedOpenSpecClose {
        writes,
        marker: Some(PreparedWrite {
            path: archive_dir.join(".openspec.yaml"),
            contents: marker,
        }),
        merged,
    })
}

/// Whether a spec's own `## History` already has a line for this plan.
///
/// Only the spec-level section counts: the same close writes requirement-level
/// History lines, so asking the merged spec would skip the spec-level line on
/// a first close.
fn names_plan(spec: Option<&Spec>, plan_id: &str) -> bool {
    let needle = format!("plan {plan_id} ");
    spec.map(|spec| spec.history().iter().any(|line| line.contains(&needle)))
        .unwrap_or(false)
}

/// Whether this plan's OpenSpec close already completed. The archive marker is
/// written last, after every spec and archive file, so a marker naming this
/// plan means a retried close must not apply the deltas again — only the
/// review report and the board save remain. A missing or unreadable marker
/// simply counts as absent: the normal close path re-runs and either succeeds
/// or reports the actual conflict.
///
/// A backfill's marker names the plan too, but it is not a close: its
/// `backfilled` key keeps it out of this check, so the plan's own close still
/// applies the deltas it recorded.
pub(crate) fn already_archived(openspec_dir: &Path, plan_id: &str) -> bool {
    let Ok(folders) = std::fs::read_dir(openspec_dir.join("changes").join("archive")) else {
        return false;
    };
    for folder in folders.flatten() {
        let Ok(text) = std::fs::read_to_string(folder.path().join(".openspec.yaml")) else {
            continue;
        };
        let Ok(metadata) = serde_norway::from_str::<Value>(&text) else {
            continue;
        };
        if metadata.get("backfilled").is_some() {
            continue;
        }
        if metadata.get("mnemo_plan").and_then(Value::as_str) == Some(plan_id) {
            return true;
        }
    }
    false
}

/// The archive folder a backfill of `plan_id` writes: a close's folder name,
/// dated and marked `-backfill`, so the two never collide.
pub(crate) fn backfill_folder_name(plan_id: &str, title: &str, date: &str) -> String {
    format!("{date}-{}-backfill", archive_slug(plan_id, title))
}

/// The merge commits a backfill's History note names, shortened to seven
/// characters each; `unknown commits` when the ledger recorded none.
fn format_merge_commits(commits: &[String]) -> String {
    if commits.is_empty() {
        return "unknown commits".to_string();
    }
    commits
        .iter()
        .map(|sha| sha.chars().take(7).collect::<String>())
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn validate_capability(capability: &str) -> Result<(), String> {
    let mut components = Path::new(capability).components();
    if capability.is_empty()
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
    {
        return Err(format!(
            "invalid OpenSpec capability '{capability}': expected one path component"
        ));
    }
    Ok(())
}

pub(crate) fn load_current_spec(specs_dir: &Path, capability: &str) -> Result<Option<Spec>, String> {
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

fn extend_delta(combined: &mut Delta, next: &Delta) {
    combined.added.extend(next.added.clone());
    combined.modified.extend(next.modified.clone());
    combined.removed.extend(next.removed.clone());
    combined.renamed.extend(next.renamed.clone());
}

fn render_proposal(plan: &PlanFile) -> String {
    let mut out = plan.goal.trim().to_string();
    if !plan.context.trim().is_empty() {
        out.push_str("\n\n");
        out.push_str(plan.context.trim());
    }
    out.push('\n');
    out
}

fn render_design(plan: &PlanFile) -> String {
    let mut out = String::new();
    if let Some(decisions) = plan
        .decisions
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        out.push_str("## Decisions\n\n");
        out.push_str(decisions.trim());
        out.push('\n');
    }
    if let Some(interfaces) = plan
        .interfaces
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("## Interfaces\n\n");
        out.push_str(interfaces.trim());
        out.push('\n');
    }
    out
}

fn render_tasks(plan: &PlanFile) -> String {
    let mut out = String::new();
    for step in &plan.steps {
        out.push_str(&format!("- [x] {}\n", step.text.trim()));
    }
    out
}

fn render_delta(delta: &Delta) -> String {
    let mut out = String::new();
    push_requirements(&mut out, "ADDED", &delta.added);
    push_requirements(&mut out, "MODIFIED", &delta.modified);
    if !delta.removed.is_empty() {
        out.push_str("## REMOVED Requirements\n\n");
        for removed in &delta.removed {
            out.push_str(&format!(
                "### Requirement: {}\n{}\n\n",
                removed.requirement, removed.reason
            ));
        }
    }
    if !delta.renamed.is_empty() {
        out.push_str("## RENAMED Requirements\n\n");
        for renamed in &delta.renamed {
            out.push_str(&format!("FROM: {}\nTO: {}\n\n", renamed.from, renamed.to));
        }
    }
    out
}

fn push_requirements(out: &mut String, operation: &str, requirements: &[Requirement]) {
    if requirements.is_empty() {
        return;
    }
    out.push_str(&format!("## {operation} Requirements\n\n"));
    for requirement in requirements {
        out.push_str(&requirement.render());
        out.push('\n');
    }
}

/// Render `<archive>/specs/<capability>/previous.md`: the pre-change blocks of
/// every requirement this plan modified, removed or renamed, so a History link
/// leads to the exact text it replaced.
fn render_previous(
    capability: &str,
    plan_id: &str,
    requirements: &[Requirement],
    sections: &[(String, String)],
) -> String {
    let mut out = format!("# {capability}: text before plan {plan_id}\n");
    for requirement in requirements {
        out.push('\n');
        out.push_str(requirement.render().trim_end());
        out.push('\n');
    }
    for (title, body) in sections {
        out.push_str(&format!("\n## Section: {title}\n"));
        let body = body.trim();
        if !body.is_empty() {
            out.push('\n');
            out.push_str(body);
            out.push('\n');
        }
    }
    out
}

/// Render `<archive>/specs/<capability>/edits.md`: the new prose each section
/// edit wrote, with the section title and its change note.
fn render_edits(capability: &str, plan_id: &str, edits: &[SpecEdit]) -> String {
    let mut out = format!("# {capability}: sections edited by plan {plan_id}\n");
    for edit in edits {
        out.push_str(&format!(
            "\n## {}\n{}\n\n",
            edit.section,
            edit.change.trim()
        ));
        let text = edit.text.trim();
        if !text.is_empty() {
            out.push_str(text);
            out.push('\n');
        }
    }
    out
}

fn with_final_newline(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}

fn archive_slug(plan_id: &str, title: &str) -> String {
    let mut title_slug = String::new();
    let mut dash = false;
    for character in title.chars() {
        if character.is_ascii_alphanumeric() {
            if dash && !title_slug.is_empty() {
                title_slug.push('-');
            }
            title_slug.push(character.to_ascii_lowercase());
            dash = false;
        } else {
            dash = true;
        }
    }
    if title_slug.is_empty() {
        return plan_id.to_string();
    }
    let title_len = 50usize.saturating_sub(plan_id.len() + 1);
    title_slug.truncate(title_len);
    let title_slug = title_slug.trim_end_matches('-');
    if title_slug.is_empty() {
        plan_id.to_string()
    } else {
        format!("{plan_id}-{title_slug}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::openspec::schema::Schema;
    use crate::openspec::{Requirement, Scenario};

    /// A live capability spec whose editable requirement already carries Why
    /// and one History line.
    const CURRENT_SPEC: &str = "# dispatch-routing\n\n## Purpose\nRouting behavior.\n\n## Requirements\n\n### Requirement: Keep me\nThe system SHALL keep the contract.\n\n#### Scenario: Contract exercised\n- **WHEN** the contract is exercised\n- **THEN** the behavior is observable\n\n### Requirement: Modify me\nThe system SHALL preserve the contract.\n\n**Why:** The old rule kept the contract stable.\n\n**History:**\n- 2026-11-01 · added · plan aaaa1111 \"First cut\" · [change](../../changes/archive/2026-11-01-aaaa1111-first-cut/)\n\n#### Scenario: Contract exercised\n- **WHEN** the contract is exercised\n- **THEN** the behavior is observable\n";

    fn openspec_dir_with_current_spec() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let capability_dir = dir.path().join("specs").join("dispatch-routing");
        std::fs::create_dir_all(&capability_dir).unwrap();
        std::fs::write(capability_dir.join("spec.md"), CURRENT_SPEC).unwrap();
        dir
    }

    fn modified_delta() -> Delta {
        let mut delta = Delta {
            capability: "dispatch-routing".to_string(),
            ..Delta::default()
        };
        delta.modified.push(Requirement::new(
            "Modify me",
            "The system MUST preserve the contract, revision two.",
            vec![Scenario::new(
                "Contract exercised",
                vec!["the contract is exercised".to_string()],
                vec!["the behavior is observable".to_string()],
                vec![],
            )],
        ));
        delta
    }

    fn close(openspec_dir: &Path, deltas: &[Delta]) {
        let resolved = Schema::resolve(openspec_dir, None).unwrap();
        let plan = PlanFile::new(
            "Remove Laya from Mnemo",
            "goal",
            "context",
            vec!["step".to_string()],
        );
        prepare_close(
            openspec_dir,
            "d834ee41",
            &plan,
            &resolved,
            SpecChanges {
                deltas,
                edits: &[],
                declared: &[],
            },
            &BTreeMap::new(),
            "2026-12-03",
        )
        .unwrap()
        .write()
        .unwrap();
    }

    #[test]
    fn close_names_declared_spec_edit_in_history() {
        let dir = openspec_dir_with_current_spec();
        let resolved = Schema::resolve(dir.path(), None).unwrap();
        let plan = PlanFile::new(
            "Update the roster",
            "goal",
            "context",
            vec!["step".to_string()],
        );
        let declared = [DeclaredSpecEdit {
            step: 2,
            capability: "dispatch-routing".to_string(),
            note: "roster table updated".to_string(),
        }];
        prepare_close(
            dir.path(),
            "d834ee41",
            &plan,
            &resolved,
            SpecChanges {
                deltas: &[],
                edits: &[],
                declared: &declared,
            },
            &BTreeMap::new(),
            "2026-12-03",
        )
        .unwrap()
        .write()
        .unwrap();
        let spec = std::fs::read_to_string(
            dir.path()
                .join("specs")
                .join("dispatch-routing")
                .join("spec.md"),
        )
        .unwrap();
        assert!(
            spec.contains("prose edited in step 2 — roster table updated"),
            "{spec}"
        );
        assert!(spec.contains("plan d834ee41"), "{spec}");
        // The hand edit's body is untouched: only the History line was added.
        assert!(
            spec.contains("The system SHALL preserve the contract."),
            "{spec}"
        );
        assert!(archive_dir(dir.path()).join(".openspec.yaml").is_file());
    }

    /// The one archive folder this close created.
    fn archive_dir(openspec_dir: &Path) -> PathBuf {
        let mut folders: Vec<PathBuf> =
            std::fs::read_dir(openspec_dir.join("changes").join("archive"))
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .collect();
        assert_eq!(folders.len(), 1, "{folders:?}");
        folders.remove(0)
    }

    #[test]
    fn close_writes_previous_md_with_the_replaced_block() {
        let dir = openspec_dir_with_current_spec();
        close(dir.path(), &[modified_delta()]);
        let previous = std::fs::read_to_string(
            archive_dir(dir.path())
                .join("specs")
                .join("dispatch-routing")
                .join("previous.md"),
        )
        .unwrap();
        assert!(
            previous.starts_with("# dispatch-routing: text before plan d834ee41\n\n"),
            "{previous}"
        );
        assert!(previous.contains("### Requirement: Modify me\n"), "{previous}");
        assert!(
            previous.contains("The system SHALL preserve the contract."),
            "{previous}"
        );
        assert!(
            previous.contains("**Why:** The old rule kept the contract stable."),
            "{previous}"
        );
        assert!(
            previous.contains("- 2026-11-01 · added · plan aaaa1111 \"First cut\""),
            "{previous}"
        );
        // Only requirements this plan changed are archived.
        assert!(!previous.contains("### Requirement: Keep me"), "{previous}");
    }

    #[test]
    fn close_applies_two_deltas_for_one_capability_in_order() {
        let dir = openspec_dir_with_current_spec();
        // First delta: revise the existing requirement and add a new one.
        let mut first = modified_delta();
        let mut added = Requirement::new(
            "Fresh requirement",
            "The system SHALL keep the new rule.",
            vec![Scenario::new(
                "Fresh used",
                vec!["the new rule is used".to_string()],
                vec!["it is kept".to_string()],
                vec![],
            )],
        );
        added.why = "The new rule needs a reason.".to_string();
        added.change = "added fresh".to_string();
        first.added.push(added);
        // Second delta: revise both again.
        let mut second = modified_delta();
        second.modified[0].text = "The system MUST preserve the contract, revision three.".to_string();
        second.modified[0].change = "revised again".to_string();
        let mut fresh = Requirement::new(
            "Fresh requirement",
            "The system MUST keep the revised rule.",
            vec![Scenario::new(
                "Fresh used",
                vec!["the new rule is used".to_string()],
                vec!["it is kept".to_string()],
                vec![],
            )],
        );
        fresh.change = "tightened fresh".to_string();
        second.modified.push(fresh);

        close(dir.path(), &[first, second]);

        let spec = std::fs::read_to_string(
            dir.path()
                .join("specs")
                .join("dispatch-routing")
                .join("spec.md"),
        )
        .unwrap();
        // The revisions collapse into one change per requirement (D5): the
        // first operation wins, the last text applies, and the replaced version
        // is kept in the Decisions block.
        let modified_lines: Vec<&str> = spec
            .lines()
            .filter(|line| line.contains("· modified ·"))
            .collect();
        assert_eq!(modified_lines.len(), 1, "{spec}");
        assert!(
            modified_lines[0].contains("revised again (revised during plan)"),
            "{spec}"
        );
        // Added-then-modified stays an add and keeps the add's why; the
        // version it replaced is recorded, not lost.
        assert!(
            spec.contains(
                "- 2026-12-03 · added · plan d834ee41 \"Remove Laya from Mnemo\" · \
                 tightened fresh (revised during plan)"
            ),
            "{spec}"
        );
        assert!(
            spec.contains(
                "Superseded during plan d834ee41: \"The system SHALL keep the new rule.\""
            ),
            "{spec}"
        );
        assert!(spec.contains("**Why:** The new rule needs a reason."), "{spec}");

        // previous.md holds the pre-plan text of the requirement the plan
        // replaced, once, never an intermediate revision. A requirement the
        // plan itself added has no pre-plan text; the version it replaced is
        // kept in its Decisions block instead (asserted above).
        let previous = std::fs::read_to_string(
            archive_dir(dir.path())
                .join("specs")
                .join("dispatch-routing")
                .join("previous.md"),
        )
        .unwrap();
        assert_eq!(previous.matches("### Requirement: Modify me").count(), 1, "{previous}");
        assert!(previous.contains("The system SHALL preserve the contract."), "{previous}");
        assert!(!previous.contains("revision three"), "{previous}");
        assert!(
            !previous.contains("### Requirement: Fresh requirement"),
            "{previous}"
        );
    }

    #[test]
    fn close_without_a_specs_artifact_archives_no_previous_md() {
        let dir = openspec_dir_with_current_spec();
        // A custom schema whose only artifact is the proposal: it archives no
        // delta spec.md, so it must archive no previous.md either.
        let schema_dir = dir.path().join("schemas").join("research");
        std::fs::create_dir_all(schema_dir.join("templates")).unwrap();
        std::fs::write(
            schema_dir.join("schema.yaml"),
            "name: research\nversion: 1\nartifacts:\n  - id: proposal\n    generates: proposal.md\n    template: proposal.md\n",
        )
        .unwrap();
        std::fs::write(schema_dir.join("templates").join("proposal.md"), "# Proposal\n").unwrap();
        let resolved = Schema::resolve(dir.path(), Some("research@1")).unwrap();
        let plan = PlanFile::new(
            "Remove Laya from Mnemo",
            "goal",
            "context",
            vec!["step".to_string()],
        );
        prepare_close(
            dir.path(),
            "d834ee41",
            &plan,
            &resolved,
            SpecChanges {
                deltas: &[modified_delta()],
                edits: &[],
                declared: &[],
            },
            &BTreeMap::new(),
            "2026-12-03",
        )
        .unwrap()
        .write()
        .unwrap();

        let archive = archive_dir(dir.path());
        assert!(archive.join("proposal.md").is_file());
        assert!(
            !archive.join("specs").exists(),
            "a schema without the specs artifact archives no spec files"
        );
        // The live spec is still updated with the recorded revision.
        let spec = std::fs::read_to_string(
            dir.path()
                .join("specs")
                .join("dispatch-routing")
                .join("spec.md"),
        )
        .unwrap();
        assert!(spec.contains("· modified ·"), "{spec}");
    }

    #[test]
    fn two_modifies_of_one_requirement_in_one_plan_both_apply() {
        let dir = openspec_dir_with_current_spec();
        // Both deltas carry the same empty change note, so their History lines
        // are identical and only the text tells the two revisions apart.
        let first = modified_delta();
        let mut second = modified_delta();
        second.modified[0].text =
            "The system MUST preserve the contract, revision three.".to_string();
        second.modified[0].revised_because =
            "the first wording allowed a silent overwrite".to_string();
        close(dir.path(), &[first, second]);

        let spec = std::fs::read_to_string(
            dir.path()
                .join("specs")
                .join("dispatch-routing")
                .join("spec.md"),
        )
        .unwrap();
        assert!(spec.contains("revision three"), "{spec}");
        // The rejected version is kept in Decisions with the reason the
        // revision gave, not as a second change to the requirement.
        assert!(
            spec.contains(
                "Superseded during plan d834ee41: \"The system MUST preserve the contract, \
                 revision two.\" — rejected because the first wording allowed a silent overwrite"
            ),
            "{spec}"
        );
        assert_eq!(spec.matches("· modified ·").count(), 1, "{spec}");

        // previous.md still holds the pre-plan block once, not the
        // intermediate revision.
        let previous = std::fs::read_to_string(
            archive_dir(dir.path())
                .join("specs")
                .join("dispatch-routing")
                .join("previous.md"),
        )
        .unwrap();
        assert_eq!(
            previous.matches("### Requirement: Modify me").count(),
            1,
            "{previous}"
        );
        assert!(
            previous.contains("The system SHALL preserve the contract."),
            "{previous}"
        );
        assert!(!previous.contains("revision two"), "{previous}");
    }

    #[test]
    fn previous_md_is_written_before_the_live_spec() {
        let dir = openspec_dir_with_current_spec();
        let resolved = Schema::resolve(dir.path(), None).unwrap();
        let plan = PlanFile::new(
            "Remove Laya from Mnemo",
            "goal",
            "context",
            vec!["step".to_string()],
        );
        let prepared = prepare_close(
            dir.path(),
            "d834ee41",
            &plan,
            &resolved,
            SpecChanges {
                deltas: &[modified_delta()],
                edits: &[],
                declared: &[],
            },
            &BTreeMap::new(),
            "2026-12-03",
        )
        .unwrap();

        let previous = prepared
            .writes
            .iter()
            .position(|write| write.path.ends_with("previous.md"))
            .expect("previous.md is staged");
        let live = prepared
            .writes
            .iter()
            .position(|write| {
                write.path
                    == dir
                        .path()
                        .join("specs")
                        .join("dispatch-routing")
                        .join("spec.md")
            })
            .expect("the live spec is staged");
        assert!(
            previous < live,
            "previous.md must be written before the live spec"
        );
        // Every file ahead of the live spec belongs to the archive, and the
        // marker stays outside the ordered writes because it is written last.
        let archive = dir.path().join("changes").join("archive");
        for write in &prepared.writes[..live] {
            assert!(
                write.path.starts_with(&archive),
                "not an archive file: {:?}",
                write.path
            );
        }
        assert!(prepared.marker.is_some());
    }

    #[test]
    fn close_history_link_points_at_the_archive_dir() {
        let dir = openspec_dir_with_current_spec();
        close(dir.path(), &[modified_delta()]);
        let spec = std::fs::read_to_string(
            dir.path()
                .join("specs")
                .join("dispatch-routing")
                .join("spec.md"),
        )
        .unwrap();
        let archive_name = archive_dir(dir.path())
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(archive_name, "2026-12-03-d834ee41-remove-laya-from-mnemo");
        assert!(
            spec.contains(&format!(
                "· modified · plan d834ee41 \"Remove Laya from Mnemo\" · text and scenarios replaced · [change](../../changes/archive/{archive_name}/)"
            )),
            "{spec}"
        );
        // The linked folder exists and holds the text this revision replaced.
        assert!(dir
            .path()
            .join("changes")
            .join("archive")
            .join(&archive_name)
            .join("specs")
            .join("dispatch-routing")
            .join("previous.md")
            .is_file());
        // The old History line survives and the canonical render adds no
        // doubled blank lines.
        assert!(
            spec.contains("- 2026-11-01 · added · plan aaaa1111 \"First cut\""),
            "{spec}"
        );
        assert!(!spec.contains("\n\n\n"), "{spec}");
    }
}

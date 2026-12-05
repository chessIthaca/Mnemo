// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! OpenSpec requirement deltas and archive-order application.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{Requirement, Scenario, Spec};

/// A set of OpenSpec changes for one capability.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delta {
    /// Capability folder and specification identity.
    pub capability: String,
    /// New requirements.
    #[serde(default)]
    pub added: Vec<Requirement>,
    /// Complete replacements for existing requirements.
    #[serde(default)]
    pub modified: Vec<Requirement>,
    /// Requirements to remove, each with an archive rationale.
    #[serde(default)]
    pub removed: Vec<RemovedRequirement>,
    /// Requirement identity changes, applied before every other operation.
    #[serde(default)]
    pub renamed: Vec<RenamedRequirement>,
}

/// A REMOVED Requirements entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedRequirement {
    /// Existing requirement name.
    #[serde(rename = "requirement", alias = "name")]
    pub requirement: String,
    /// Why the requirement is no longer part of the current state.
    pub reason: String,
}

/// A RENAMED Requirements entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenamedRequirement {
    /// Existing requirement name.
    pub from: String,
    /// New, unused requirement name.
    pub to: String,
}

/// Delta operation attached to a conflict, suitable for user-facing errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaOperation {
    Added,
    Modified,
    Removed,
    Renamed,
}

impl std::fmt::Display for DeltaOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Added => "ADDED",
            Self::Modified => "MODIFIED",
            Self::Removed => "REMOVED",
            Self::Renamed => "RENAMED",
        };
        f.write_str(name)
    }
}

/// A validation or merge conflict. Requirement conflicts always include the
/// affected requirement name so plan creation and plan close can act on it.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DeltaConflict {
    /// The delta was presented for a different specification.
    #[error("delta capability '{delta}' does not match spec capability '{spec}'")]
    CapabilityMismatch { delta: String, spec: String },
    /// MODIFIED, REMOVED, or RENAMED refers to an absent requirement.
    #[error("{operation} requirement '{requirement}' does not exist in capability '{capability}'")]
    MissingRequirement {
        operation: DeltaOperation,
        capability: String,
        requirement: String,
    },
    /// ADDED or a rename target would make requirement names non-unique.
    #[error("{operation} requirement '{requirement}' already exists in capability '{capability}'")]
    ExistingRequirement {
        operation: DeltaOperation,
        capability: String,
        requirement: String,
    },
    /// Normative prose must use OpenSpec's SHALL or MUST vocabulary.
    #[error("{operation} requirement '{requirement}' must contain SHALL or MUST text")]
    MissingNormativeText {
        operation: DeltaOperation,
        requirement: String,
    },
    /// Every requirement needs at least one acceptance scenario.
    #[error("{operation} requirement '{requirement}' must have at least one scenario")]
    MissingScenario {
        operation: DeltaOperation,
        requirement: String,
    },
    /// A scenario must have a non-empty WHEN bullet.
    #[error("{operation} requirement '{requirement}' scenario '{scenario}' is missing WHEN")]
    MissingWhen {
        operation: DeltaOperation,
        requirement: String,
        scenario: String,
    },
    /// A scenario must have a non-empty THEN bullet.
    #[error("{operation} requirement '{requirement}' scenario '{scenario}' is missing THEN")]
    MissingThen {
        operation: DeltaOperation,
        requirement: String,
        scenario: String,
    },
    /// REMOVED entries carry a reason in the archive.
    #[error("REMOVED requirement '{requirement}' must include a reason")]
    MissingRemovalReason { requirement: String },
}

impl Delta {
    /// Validate this delta against a specification without modifying it.
    ///
    /// Validation follows archive order, so later operations see earlier
    /// renames and removals. Pass `None` for a capability that has no spec yet.
    pub fn validate(&self, spec: Option<&Spec>) -> Result<(), DeltaConflict> {
        apply(spec, self).map(|_| ())
    }
}

/// Apply a delta in OpenSpec archive order: RENAMED, REMOVED, MODIFIED, ADDED.
///
/// The input is cloned and never mutated. A missing specification (`None`)
/// creates a new capability; any non-ADDED entry then fails as a missing
/// requirement conflict.
pub fn apply(spec: Option<&Spec>, delta: &Delta) -> Result<Spec, DeltaConflict> {
    let mut result = match spec {
        Some(spec) => {
            if capability_key(spec.capability()) != capability_key(&delta.capability) {
                return Err(DeltaConflict::CapabilityMismatch {
                    delta: delta.capability.clone(),
                    spec: spec.capability().to_string(),
                });
            }
            spec.clone()
        }
        None => Spec::new(delta.capability.clone()),
    };

    for rename in &delta.renamed {
        require_exists(&result, DeltaOperation::Renamed, &rename.from)?;
        if result.requirement(&rename.to).is_some() {
            return Err(DeltaConflict::ExistingRequirement {
                operation: DeltaOperation::Renamed,
                capability: delta.capability.clone(),
                requirement: rename.to.clone(),
            });
        }
        result.rename_requirement(&rename.from, &rename.to);
    }
    for removed in &delta.removed {
        require_exists(&result, DeltaOperation::Removed, &removed.requirement)?;
        if removed.reason.trim().is_empty() {
            return Err(DeltaConflict::MissingRemovalReason {
                requirement: removed.requirement.clone(),
            });
        }
        result.remove_requirement(&removed.requirement);
    }
    for requirement in &delta.modified {
        require_exists(&result, DeltaOperation::Modified, &requirement.name)?;
        validate_requirement(DeltaOperation::Modified, requirement)?;
        result.replace_requirement(&requirement.name, requirement.clone());
    }
    for requirement in &delta.added {
        if result.requirement(&requirement.name).is_some() {
            return Err(DeltaConflict::ExistingRequirement {
                operation: DeltaOperation::Added,
                capability: delta.capability.clone(),
                requirement: requirement.name.clone(),
            });
        }
        validate_requirement(DeltaOperation::Added, requirement)?;
        result.add_requirement(requirement.clone());
    }
    Ok(result)
}

/// The archive context a closing plan stamps onto the requirements it changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provenance {
    /// Closing date, `YYYY-MM-DD`.
    pub date: String,
    /// The closed plan's id.
    pub plan_id: String,
    /// The closed plan's title, rendered verbatim inside double quotes.
    pub plan_title: String,
    /// Link to the archived change, relative to a capability's `spec.md`.
    pub archive_link: String,
}

/// Apply a delta and record the change in the current-state specification.
///
/// This is the closing path: it runs the same operations in the same
/// RENAMED, REMOVED, MODIFIED, ADDED order as [`apply`] but fills each touched
/// requirement's reasoning and revision history. `why` and `decisions` come
/// from the delta (an empty one keeps the old value), History gains one dated
/// line naming the plan and the archived change, and a removed requirement
/// moves to the `## Removed Requirements` section instead of disappearing.
///
/// The returned requirements are the pre-change blocks of every MODIFIED,
/// REMOVED or RENAMED entry, in document order and once each, for the
/// archive's `previous.md`. `why` is never required here: plans already on the
/// board keep closing, and only the plan tools ask for a reason.
pub fn apply_recorded(
    spec: Option<&Spec>,
    delta: &Delta,
    provenance: &Provenance,
) -> Result<(Spec, Vec<Requirement>), DeltaConflict> {
    let mut result = match spec {
        Some(spec) => {
            if capability_key(spec.capability()) != capability_key(&delta.capability) {
                return Err(DeltaConflict::CapabilityMismatch {
                    delta: delta.capability.clone(),
                    spec: spec.capability().to_string(),
                });
            }
            spec.clone()
        }
        None => Spec::new(delta.capability.clone()),
    };
    let mut previous: Vec<Requirement> = Vec::new();
    // Names already snapshotted in this delta, so a requirement renamed and
    // then modified is recorded once, under the name it had before the rename.
    let mut recorded: HashSet<String> = HashSet::new();

    for rename in &delta.renamed {
        let line = history_line(provenance, "renamed", &format!("from {}", rename.from));
        // A close retried after a partial write re-applies this delta to the
        // spec it already changed. This plan's own History line on the target
        // name means the rename is already recorded: appending it again would
        // duplicate it, and the intermediate text is not a pre-change block.
        if recorded_on(&result, &rename.to, &line) {
            continue;
        }
        require_exists(&result, DeltaOperation::Renamed, &rename.from)?;
        if result.requirement(&rename.to).is_some() {
            return Err(DeltaConflict::ExistingRequirement {
                operation: DeltaOperation::Renamed,
                capability: delta.capability.clone(),
                requirement: rename.to.clone(),
            });
        }
        let before = existing(&result, &rename.from);
        record_once(&mut previous, &mut recorded, &before);
        let mut renamed = before;
        renamed.name = rename.to.clone();
        renamed.original = None;
        renamed.history.push(line);
        result.rename_requirement(&rename.from, &rename.to);
        result.replace_requirement(&rename.to, renamed);
        recorded.insert(rename.to.clone());
    }
    for removed in &delta.removed {
        require_exists(&result, DeltaOperation::Removed, &removed.requirement)?;
        if removed.reason.trim().is_empty() {
            return Err(DeltaConflict::MissingRemovalReason {
                requirement: removed.requirement.clone(),
            });
        }
        let before = existing(&result, &removed.requirement);
        record_once(&mut previous, &mut recorded, &before);
        result.remove_requirement(&removed.requirement);
        result.add_removed_requirement(&removed_entry(provenance, &before, removed.reason.trim()));
    }
    for requirement in &delta.modified {
        let note = if requirement.change.trim().is_empty() {
            "text and scenarios replaced"
        } else {
            requirement.change.trim()
        };
        let line = history_line(provenance, "modified", note);
        // Already applied by an earlier, partially written close: its History
        // line is the last one AND the requirement already carries this
        // delta's rule and scenarios. The line alone never proves it — two
        // MODIFIED deltas of one plan with the same change note build the same
        // line — so the text is compared too, and a real second revision still
        // appends its own line.
        if already_applied(&result, requirement, &line) {
            continue;
        }
        require_exists(&result, DeltaOperation::Modified, &requirement.name)?;
        validate_requirement(DeltaOperation::Modified, requirement)?;
        let before = existing(&result, &requirement.name);
        record_once(&mut previous, &mut recorded, &before);
        let mut replacement = requirement.clone();
        if replacement.why.trim().is_empty() {
            replacement.why = before.why.clone();
        }
        if replacement.decisions.is_empty() {
            replacement.decisions = before.decisions.clone();
        }
        replacement.history = before.history.clone();
        replacement.history.push(line);
        replacement.original = None;
        result.replace_requirement(&requirement.name, replacement);
    }
    for requirement in &delta.added {
        if result.requirement(&requirement.name).is_some() {
            return Err(DeltaConflict::ExistingRequirement {
                operation: DeltaOperation::Added,
                capability: delta.capability.clone(),
                requirement: requirement.name.clone(),
            });
        }
        validate_requirement(DeltaOperation::Added, requirement)?;
        let mut added = requirement.clone();
        added.history = vec![history_line(provenance, "added", requirement.change.trim())];
        added.original = None;
        result.add_requirement(added);
    }
    Ok((result, previous))
}

/// The earlier versions of one requirement a plan revised inside itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Superseded {
    /// Capability whose requirement was revised.
    pub capability: String,
    /// Requirement name.
    pub requirement: String,
    /// Each replaced rule text paired with the reason the version that
    /// replaced it gave, in the order it was written.
    pub versions: Vec<(String, String)>,
}

/// Collapse the versions of every requirement one plan revised inside itself.
///
/// A plan that writes a requirement and then modifies it again ends up with
/// several deltas for one name. At close the first occurrence keeps its
/// operation — a requirement the plan added stays ADDED — while the last
/// version supplies the text, scenarios, why and change note. Every replaced
/// version becomes a Decisions line naming the plan and the reason the
/// version that replaced it gave, and the change note gains
/// ` (revised during plan)` so the single History line the close writes says
/// the rule moved inside the plan. The returned [`Superseded`] entries carry
/// the same trail for a close report.
///
/// A requirement the plan also renames or removes is left alone: that is a
/// different identity, not a revision. A delta left with no operation at all
/// is dropped; the rest keep their order.
pub fn consolidate_revisions(deltas: &[Delta], plan_id: &str) -> (Vec<Delta>, Vec<Superseded>) {
    // A requirement the plan renames or removes is a different identity, so it
    // is never folded into a revision chain.
    let mut claimed: HashSet<(String, String)> = HashSet::new();
    for delta in deltas {
        let capability = capability_key(&delta.capability);
        for rename in &delta.renamed {
            claimed.insert((capability.clone(), rename.from.clone()));
            claimed.insert((capability.clone(), rename.to.clone()));
        }
        for removed in &delta.removed {
            claimed.insert((capability.clone(), removed.requirement.clone()));
        }
    }

    // Every ADDED or MODIFIED occurrence of a requirement, in plan order.
    let mut keys: Vec<(String, String)> = Vec::new();
    let mut occurrences: Vec<Vec<(usize, bool, Requirement)>> = Vec::new();
    for (index, delta) in deltas.iter().enumerate() {
        let capability = capability_key(&delta.capability);
        let entries = delta
            .added
            .iter()
            .map(|requirement| (true, requirement))
            .chain(delta.modified.iter().map(|requirement| (false, requirement)));
        for (added, requirement) in entries {
            let key = (capability.clone(), requirement.name.clone());
            match keys.iter().position(|known| known == &key) {
                Some(position) => occurrences[position].push((index, added, requirement.clone())),
                None => {
                    keys.push(key);
                    occurrences.push(vec![(index, added, requirement.clone())]);
                }
            }
        }
    }

    let mut consolidated = deltas.to_vec();
    let mut superseded = Vec::new();
    for (key, versions_found) in keys.iter().zip(occurrences) {
        if versions_found.len() < 2 || claimed.contains(key) {
            continue;
        }
        let (capability, name) = key;
        let last = versions_found
            .last()
            .map(|(_, _, requirement)| requirement.clone())
            .expect("a revision chain has at least two versions");
        let mut versions = Vec::new();
        for pair in versions_found.windows(2) {
            let reason = pair[1].2.revised_because.trim();
            versions.push((
                pair[0].2.text.trim().to_string(),
                if reason.is_empty() {
                    "no reason recorded".to_string()
                } else {
                    reason.to_string()
                },
            ));
        }
        let why = versions_found
            .iter()
            .rev()
            .map(|(_, _, requirement)| requirement.why.trim())
            .find(|why| !why.is_empty())
            .unwrap_or_default();
        let change = versions_found
            .iter()
            .rev()
            .map(|(_, _, requirement)| requirement.change.trim())
            .find(|change| !change.is_empty());
        let decisions = versions_found
            .iter()
            .rev()
            .map(|(_, _, requirement)| &requirement.decisions)
            .find(|decisions| !decisions.is_empty());

        let mut requirement = last;
        requirement.why = why.to_string();
        requirement.change = match change {
            Some(change) => format!("{change} (revised during plan)"),
            None => "revised during plan".to_string(),
        };
        requirement.decisions = decisions.cloned().unwrap_or_default();
        for (text, reason) in &versions {
            requirement.decisions.push(format!(
                "Superseded during plan {plan_id}: \"{}\" — rejected because {reason}",
                excerpt(text, 160)
            ));
        }

        // The first occurrence keeps the operation and its place in the plan.
        let first = &versions_found[0];
        let slot = if first.1 {
            consolidated[first.0]
                .added
                .iter_mut()
                .find(|entry| &entry.name == name)
        } else {
            consolidated[first.0]
                .modified
                .iter_mut()
                .find(|entry| &entry.name == name)
        };
        if let Some(slot) = slot {
            *slot = requirement;
        }
        for (index, added, earlier) in &versions_found[1..] {
            let delta = &mut consolidated[*index];
            if *added {
                delta.added.retain(|entry| entry.name != earlier.name);
            } else {
                delta.modified.retain(|entry| entry.name != earlier.name);
            }
        }
        superseded.push(Superseded {
            capability: capability.clone(),
            requirement: name.clone(),
            versions,
        });
    }

    consolidated.retain(|delta| {
        !(delta.added.is_empty()
            && delta.modified.is_empty()
            && delta.removed.is_empty()
            && delta.renamed.is_empty())
    });
    (consolidated, superseded)
}

/// One line-sized excerpt of a requirement rule, cut at `limit` characters.
fn excerpt(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= limit {
        return flat;
    }
    let mut cut: String = flat.chars().take(limit).collect();
    cut.push('…');
    cut
}

/// Plain-words lines describing what a plan's deltas change.
///
/// One line per delta entry — `added "X"`, `modified "X" — note`,
/// `removed "X"`, `renamed "A" → "B"` — for a plan card, a close notice or
/// the spec-level History summary.
pub fn summary_lines(deltas: &[Delta]) -> Vec<String> {
    let mut lines = Vec::new();
    for delta in deltas {
        for requirement in &delta.added {
            lines.push(summary_line("added", &requirement.name, &requirement.change));
        }
        for requirement in &delta.modified {
            lines.push(summary_line(
                "modified",
                &requirement.name,
                &requirement.change,
            ));
        }
        for removed in &delta.removed {
            lines.push(format!("removed \"{}\"", removed.requirement));
        }
        for rename in &delta.renamed {
            lines.push(format!(
                "renamed \"{}\" → \"{}\"",
                rename.from, rename.to
            ));
        }
    }
    lines
}

/// One `added`/`modified` summary line, with the change note when there is one.
fn summary_line(operation: &str, name: &str, change: &str) -> String {
    let change = change.trim();
    if change.is_empty() {
        format!("{operation} \"{name}\"")
    } else {
        format!("{operation} \"{name}\" — {change}")
    }
}

/// One History line: date · operation · plan id and title · note · change link.
///
/// The plan title is rendered verbatim and the note is omitted when it is
/// empty; the archived change is always linked last.
fn history_line(provenance: &Provenance, operation: &str, note: &str) -> String {
    let mut line = format!(
        "- {} · {} · plan {} \"{}\"",
        provenance.date, operation, provenance.plan_id, provenance.plan_title
    );
    let note = note.trim();
    if !note.is_empty() {
        line.push_str(" · ");
        line.push_str(note);
    }
    line.push_str(" · [change](");
    line.push_str(&provenance.archive_link);
    line.push(')');
    line
}

/// One `## Removed Requirements` entry: the reason line, then the
/// requirement's last Why and History blocks verbatim.
fn removed_entry(provenance: &Provenance, requirement: &Requirement, reason: &str) -> String {
    let mut out = format!(
        "### {}\nRemoved {} by plan {} \"{}\": {reason} · [change]({})",
        requirement.name,
        provenance.date,
        provenance.plan_id,
        provenance.plan_title,
        provenance.archive_link
    );
    out.push('\n');
    out.push_str(&requirement.render_why_block());
    out.push_str(&requirement.render_history_block());
    out
}

/// A requirement already checked to exist, cloned for its pre-change block.
fn existing(spec: &Spec, name: &str) -> Requirement {
    spec.requirement(name)
        .cloned()
        .expect("a requirement checked to exist")
}

/// Whether this plan's History line is already the last one on `name` — the
/// mark of a rename an earlier, partially written close already applied. A
/// real second rename has a different `from`, so its line differs.
fn recorded_on(spec: &Spec, name: &str, line: &str) -> bool {
    spec.requirement(name)
        .and_then(|requirement| requirement.history.last())
        .is_some_and(|last| last == line)
}

/// Whether a MODIFIED entry is already in `spec`: its History line is the last
/// one and the requirement already carries the delta's text, scenarios, why
/// and decisions.
///
/// The line alone is not enough — two MODIFIED deltas in one plan with the
/// same (or empty) change note build the same line — so every field the
/// operation writes is compared before it is treated as already applied. An
/// empty delta `why`/`decisions` means "keep the current value", which the
/// apply reproduces unchanged, so it never blocks the comparison; a non-empty
/// one must already be in place, or the delta's reasoning would be skipped.
fn already_applied(spec: &Spec, requirement: &Requirement, line: &str) -> bool {
    let Some(current) = spec.requirement(&requirement.name) else {
        return false;
    };
    if !current.history.last().is_some_and(|last| last == line) {
        return false;
    }
    if current.text.trim() != requirement.text.trim()
        || !same_scenarios(&current.scenarios, &requirement.scenarios)
    {
        return false;
    }
    if !requirement.why.trim().is_empty() && current.why.trim() != requirement.why.trim() {
        return false;
    }
    if !requirement.decisions.is_empty() && !same_values(&current.decisions, &requirement.decisions) {
        return false;
    }
    true
}

/// Whether two scenario lists describe the same WHEN, THEN and AND bullets.
fn same_scenarios(current: &[Scenario], next: &[Scenario]) -> bool {
    current.len() == next.len()
        && current.iter().zip(next).all(|(current, next)| {
            current.name.trim() == next.name.trim()
                && same_values(&current.when, &next.when)
                && same_values(&current.then, &next.then)
                && same_values(&current.and, &next.and)
        })
}

/// Whether two value lists (bullets, decisions) hold the same trimmed values,
/// in order.
fn same_values(current: &[String], next: &[String]) -> bool {
    current.len() == next.len()
        && current
            .iter()
            .zip(next)
            .all(|(current, next)| current.trim() == next.trim())
}

/// Snapshot a requirement's pre-change block once per delta.
fn record_once(
    previous: &mut Vec<Requirement>,
    recorded: &mut HashSet<String>,
    requirement: &Requirement,
) {
    if recorded.insert(requirement.name.clone()) {
        previous.push(requirement.clone());
    }
}

fn capability_key(value: &str) -> String {
    value
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("-")
}

fn require_exists(
    spec: &Spec,
    operation: DeltaOperation,
    requirement: &str,
) -> Result<(), DeltaConflict> {
    if spec.requirement(requirement).is_some() {
        Ok(())
    } else {
        Err(DeltaConflict::MissingRequirement {
            operation,
            capability: spec.capability().to_string(),
            requirement: requirement.to_string(),
        })
    }
}

fn validate_requirement(
    operation: DeltaOperation,
    requirement: &Requirement,
) -> Result<(), DeltaConflict> {
    let normative = requirement
        .text
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| matches!(word, "SHALL" | "MUST"));
    if !normative {
        return Err(DeltaConflict::MissingNormativeText {
            operation,
            requirement: requirement.name.clone(),
        });
    }
    if requirement.scenarios.is_empty() {
        return Err(DeltaConflict::MissingScenario {
            operation,
            requirement: requirement.name.clone(),
        });
    }
    for scenario in &requirement.scenarios {
        if !scenario.when.iter().any(|value| !value.trim().is_empty()) {
            return Err(DeltaConflict::MissingWhen {
                operation,
                requirement: requirement.name.clone(),
                scenario: scenario.name.clone(),
            });
        }
        if !scenario.then.iter().any(|value| !value.trim().is_empty()) {
            return Err(DeltaConflict::MissingThen {
                operation,
                requirement: requirement.name.clone(),
                scenario: scenario.name.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openspec::Scenario;

    fn requirement(name: &str) -> Requirement {
        Requirement::new(
            name,
            "The system SHALL preserve the contract.",
            vec![Scenario::new(
                "Contract exercised",
                vec!["the contract is exercised".to_string()],
                vec!["the behavior is observable".to_string()],
                vec![],
            )],
        )
    }

    fn base() -> Spec {
        let mut spec = Spec::new("dispatch-routing");
        for name in ["Old name", "Remove me", "Modify me", "Stay"] {
            spec.add_requirement(requirement(name));
        }
        spec
    }

    fn delta() -> Delta {
        Delta {
            capability: "dispatch-routing".to_string(),
            ..Delta::default()
        }
    }

    #[test]
    fn every_delta_kind_applies_in_archive_order() {
        let original = base();
        let mut change = delta();
        change.renamed.push(RenamedRequirement {
            from: "Old name".to_string(),
            to: "New name".to_string(),
        });
        change.removed.push(RemovedRequirement {
            requirement: "Remove me".to_string(),
            reason: "The behavior was retired.".to_string(),
        });
        change.modified.push(Requirement::new(
            "Modify me",
            "The system MUST use the new behavior.",
            requirement("ignored").scenarios,
        ));
        change.added.push(requirement("Added requirement"));
        let result = apply(Some(&original), &change).unwrap();
        let names: Vec<_> = result
            .requirements()
            .iter()
            .map(|req| req.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["New name", "Modify me", "Stay", "Added requirement"]
        );
        assert!(result
            .requirement("Modify me")
            .unwrap()
            .text
            .contains("MUST"));
        assert!(original.requirement("Old name").is_some());
        assert!(original.requirement("Remove me").is_some());
        assert!(result.render().contains("### Requirement: New name"));
    }

    #[test]
    fn later_operations_see_renames_and_removals() {
        let original = base();
        let mut change = delta();
        change.renamed.push(RenamedRequirement {
            from: "Old name".to_string(),
            to: "Modify me next".to_string(),
        });
        change.modified.push(Requirement::new(
            "Modify me next",
            "The system MUST use the renamed identity.",
            requirement("ignored").scenarios,
        ));
        change.removed.push(RemovedRequirement {
            requirement: "Remove me".to_string(),
            reason: "Replaced by an updated requirement.".to_string(),
        });
        change.added.push(requirement("Remove me"));
        let result = apply(Some(&original), &change).unwrap();
        assert!(result.requirement("Modify me next").is_some());
        assert!(result.requirement("Old name").is_none());
        assert!(result.requirement("Remove me").is_some());
    }

    #[test]
    fn missing_capability_is_created_from_added_only() {
        let mut change = delta();
        change.added.push(requirement("First requirement"));
        let result = apply(None, &change).unwrap();
        assert_eq!(result.capability(), "dispatch-routing");
        assert_eq!(result.requirements().len(), 1);
        assert!(result.render().contains("# dispatch-routing"));
    }

    #[test]
    fn human_heading_matches_folder_identity_and_unknown_sections_survive() {
        let original = Spec::parse(
            "# Dispatch routing\n\n## Purpose\nRouting behavior.\n\n## Requirements\n\n### Requirement: Stay\nThe system SHALL stay.\n\n#### Scenario: Used\n- **WHEN** it is used\n- **THEN** it stays\n\n## Notes\nRetained *verbatim*.\n",
        )
        .unwrap();
        let mut change = delta();
        change.modified.push(Requirement::new(
            "Stay",
            "The system MUST stay.",
            requirement("ignored").scenarios,
        ));
        let rendered = apply(Some(&original), &change).unwrap().render();
        assert!(rendered.contains("The system MUST stay."));
        assert!(rendered.contains("## Notes\nRetained *verbatim*.\n"));
    }

    #[test]
    fn absent_names_are_conflicts_for_each_existing_requirement_operation() {
        for (operation, change) in [
            (DeltaOperation::Modified, {
                let mut d = delta();
                d.modified.push(requirement("Absent"));
                d
            }),
            (DeltaOperation::Removed, {
                let mut d = delta();
                d.removed.push(RemovedRequirement {
                    requirement: "Absent".to_string(),
                    reason: "Gone.".to_string(),
                });
                d
            }),
            (DeltaOperation::Renamed, {
                let mut d = delta();
                d.renamed.push(RenamedRequirement {
                    from: "Absent".to_string(),
                    to: "New".to_string(),
                });
                d
            }),
        ] {
            let error = apply(Some(&base()), &change).unwrap_err();
            assert_eq!(
                error,
                DeltaConflict::MissingRequirement {
                    operation,
                    capability: "dispatch-routing".to_string(),
                    requirement: "Absent".to_string(),
                }
            );
            assert!(error.to_string().contains("Absent"));
        }
    }

    #[test]
    fn added_and_rename_collisions_name_the_requirement() {
        let mut added = delta();
        added.added.push(requirement("Stay"));
        assert_eq!(
            apply(Some(&base()), &added),
            Err(DeltaConflict::ExistingRequirement {
                operation: DeltaOperation::Added,
                capability: "dispatch-routing".to_string(),
                requirement: "Stay".to_string(),
            })
        );
        let mut renamed = delta();
        renamed.renamed.push(RenamedRequirement {
            from: "Old name".to_string(),
            to: "Stay".to_string(),
        });
        assert_eq!(
            apply(Some(&base()), &renamed),
            Err(DeltaConflict::ExistingRequirement {
                operation: DeltaOperation::Renamed,
                capability: "dispatch-routing".to_string(),
                requirement: "Stay".to_string(),
            })
        );
    }

    #[test]
    fn requirement_validation_covers_normative_text_and_scenarios() {
        let cases = [
            (
                Requirement::new("Bad text", "The system records events.", vec![]),
                DeltaConflict::MissingNormativeText {
                    operation: DeltaOperation::Added,
                    requirement: "Bad text".to_string(),
                },
            ),
            (
                Requirement::new("No scenarios", "The system SHALL work.", vec![]),
                DeltaConflict::MissingScenario {
                    operation: DeltaOperation::Added,
                    requirement: "No scenarios".to_string(),
                },
            ),
            (
                Requirement::new(
                    "No when",
                    "The system SHALL work.",
                    vec![Scenario::new(
                        "Incomplete",
                        vec![],
                        vec!["it works".to_string()],
                        vec![],
                    )],
                ),
                DeltaConflict::MissingWhen {
                    operation: DeltaOperation::Added,
                    requirement: "No when".to_string(),
                    scenario: "Incomplete".to_string(),
                },
            ),
            (
                Requirement::new(
                    "No then",
                    "The system SHALL work.",
                    vec![Scenario::new(
                        "Incomplete",
                        vec!["it is used".to_string()],
                        vec!["  ".to_string()],
                        vec![],
                    )],
                ),
                DeltaConflict::MissingThen {
                    operation: DeltaOperation::Added,
                    requirement: "No then".to_string(),
                    scenario: "Incomplete".to_string(),
                },
            ),
        ];
        for (invalid, expected) in cases {
            let mut change = delta();
            change.added.push(invalid);
            assert_eq!(change.validate(Some(&base())), Err(expected));
        }
    }

    #[test]
    fn removal_reason_and_capability_are_validated() {
        let mut removed = delta();
        removed.removed.push(RemovedRequirement {
            requirement: "Stay".to_string(),
            reason: "  ".to_string(),
        });
        assert_eq!(
            removed.validate(Some(&base())),
            Err(DeltaConflict::MissingRemovalReason {
                requirement: "Stay".to_string()
            })
        );
        let wrong = Delta {
            capability: "other-capability".to_string(),
            ..Delta::default()
        };
        assert_eq!(
            wrong.validate(Some(&base())),
            Err(DeltaConflict::CapabilityMismatch {
                delta: "other-capability".to_string(),
                spec: "dispatch-routing".to_string(),
            })
        );
    }

    /// Three requirements, each with a scenario, separated by one blank line —
    /// the shape a live `spec.md` has between requirements.
    const THREE_REQUIREMENTS: &str = "# Dispatch routing\n\n## Purpose\nRouting behavior.\n\n## Requirements\n\n### Requirement: Alpha\nThe system SHALL keep alpha.\n\n#### Scenario: Alpha used\n- **WHEN** alpha is used\n- **THEN** alpha is kept\n\n### Requirement: Beta\nThe system SHALL keep beta.\n\n#### Scenario: Beta used\n- **WHEN** beta is used\n- **THEN** beta is kept\n\n### Requirement: Gamma\nThe system SHALL keep gamma.\n\n#### Scenario: Gamma used\n- **WHEN** gamma is used\n- **THEN** gamma is kept\n";

    const BETA_BLOCK: &str = "### Requirement: Beta\nThe system SHALL keep beta.\n\n#### Scenario: Beta used\n- **WHEN** beta is used\n- **THEN** beta is kept\n";

    const GAMMA_BLOCK: &str = "### Requirement: Gamma\nThe system SHALL keep gamma.\n\n#### Scenario: Gamma used\n- **WHEN** gamma is used\n- **THEN** gamma is kept\n";

    fn modify_alpha(text: &str) -> Delta {
        let mut change = delta();
        change.modified.push(Requirement::new(
            "Alpha",
            text,
            requirement("ignored").scenarios,
        ));
        change
    }

    #[test]
    fn modified_delta_keeps_one_blank_line_between_requirements() {
        let original = Spec::parse(THREE_REQUIREMENTS).unwrap();
        let first = apply(
            Some(&original),
            &modify_alpha("The system MUST keep alpha, revision two."),
        )
        .unwrap()
        .render();
        assert!(
            !first.contains("\n\n\n"),
            "the first merge doubled a blank line:\n{first}"
        );

        let reparsed = Spec::parse(&first).unwrap();
        let second = apply(
            Some(&reparsed),
            &modify_alpha("The system MUST keep alpha, revision three."),
        )
        .unwrap()
        .render();
        assert!(
            !second.contains("\n\n\n"),
            "the second merge doubled a blank line:\n{second}"
        );
        assert!(
            second.contains("The system MUST keep alpha, revision three."),
            "{second}"
        );
        assert_eq!(second.matches(BETA_BLOCK).count(), 1, "{second}");
        assert_eq!(second.matches(GAMMA_BLOCK).count(), 1, "{second}");
    }

    /// The archive context a closing plan stamps onto the requirements.
    fn provenance() -> Provenance {
        Provenance {
            date: "2026-12-03".to_string(),
            plan_id: "d834ee41".to_string(),
            plan_title: "Remove Laya from Mnemo".to_string(),
            archive_link: "../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo/"
                .to_string(),
        }
    }

    const HISTORY_LINK: &str =
        "[change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo/)";

    /// A live spec whose one editable requirement already carries Why,
    /// Decisions and History.
    const RECORDED_BASE: &str = "# dispatch-routing\n\n## Purpose\nRouting behavior.\n\n## Requirements\n\n### Requirement: Keep me\nThe system SHALL keep the contract.\n\n#### Scenario: Contract exercised\n- **WHEN** the contract is exercised\n- **THEN** the behavior is observable\n\n### Requirement: Modify me\nThe system SHALL preserve the contract.\n\n**Why:** The old rule kept the contract stable.\n\n**Decisions:**\n- Keep the requirement small\n\n**History:**\n- 2026-11-01 · added · plan aaaa1111 \"First cut\" · [change](../../changes/archive/2026-11-01-aaaa1111-first-cut/)\n\n#### Scenario: Contract exercised\n- **WHEN** the contract is exercised\n- **THEN** the behavior is observable\n";

    #[test]
    fn apply_recorded_added_writes_why_and_one_history_line() {
        let mut change = delta();
        let mut added = requirement("Added requirement");
        added.why = "A rule without a reason cannot be judged.".to_string();
        added.decisions = vec!["Keep it small".to_string()];
        added.change = "first cut".to_string();
        change.added.push(added);
        change.added.push(requirement("Bare requirement"));

        let (result, previous) = apply_recorded(None, &change, &provenance()).unwrap();
        assert!(previous.is_empty());
        let recorded = result.requirement("Added requirement").unwrap();
        assert_eq!(recorded.why, "A rule without a reason cannot be judged.");
        assert_eq!(recorded.decisions, ["Keep it small"]);
        assert_eq!(
            recorded.history,
            [format!(
                "- 2026-12-03 · added · plan d834ee41 \"Remove Laya from Mnemo\" · first cut · {HISTORY_LINK}"
            )]
        );
        // Without a change note the History line omits that field.
        assert_eq!(
            result.requirement("Bare requirement").unwrap().history,
            [format!(
                "- 2026-12-03 · added · plan d834ee41 \"Remove Laya from Mnemo\" · {HISTORY_LINK}"
            )]
        );
        let rendered = result.render();
        assert_eq!(rendered.matches("**History:**").count(), 2, "{rendered}");
        assert!(
            rendered.contains("**Why:** A rule without a reason cannot be judged."),
            "{rendered}"
        );
    }

    #[test]
    fn apply_recorded_modified_appends_history_and_keeps_old_why_when_empty() {
        let original = Spec::parse(RECORDED_BASE).unwrap();
        let mut change = delta();
        let mut modified = requirement("Modify me");
        modified.text = "The system MUST preserve the contract, revision two.".to_string();
        modified.change = "tightened the rule".to_string();
        change.modified.push(modified);

        let (result, previous) = apply_recorded(Some(&original), &change, &provenance()).unwrap();
        let recorded = result.requirement("Modify me").unwrap();
        assert_eq!(recorded.why, "The old rule kept the contract stable.");
        assert_eq!(recorded.decisions, ["Keep the requirement small"]);
        assert_eq!(
            recorded.history,
            [
                "- 2026-11-01 · added · plan aaaa1111 \"First cut\" · [change](../../changes/archive/2026-11-01-aaaa1111-first-cut/)",
                "- 2026-12-03 · modified · plan d834ee41 \"Remove Laya from Mnemo\" · tightened the rule · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo/)"
            ]
        );
        assert_eq!(previous.len(), 1);
        assert_eq!(previous[0].name, "Modify me");
        assert!(
            previous[0]
                .render()
                .contains("**Why:** The old rule kept the contract stable."),
            "the pre-change block keeps its old text"
        );

        // An empty change note falls back to the fixed note.
        let mut again = delta();
        let mut modified = requirement("Modify me");
        modified.text = "The system MUST preserve the contract, revision three.".to_string();
        again.modified.push(modified);
        let (result, _) = apply_recorded(Some(&result), &again, &provenance()).unwrap();
        assert_eq!(
            result.requirement("Modify me").unwrap().history[2],
            "- 2026-12-03 · modified · plan d834ee41 \"Remove Laya from Mnemo\" · text and scenarios replaced · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo/)"
        );
        // The canonical renderer keeps exactly one blank line between blocks.
        let rendered = result.render();
        assert!(!rendered.contains("\n\n\n"), "{rendered}");
    }

    #[test]
    fn apply_recorded_renamed_records_the_old_name() {
        let original = Spec::parse(RECORDED_BASE).unwrap();
        let mut change = delta();
        change.renamed.push(RenamedRequirement {
            from: "Modify me".to_string(),
            to: "Renamed requirement".to_string(),
        });

        let (result, previous) = apply_recorded(Some(&original), &change, &provenance()).unwrap();
        let recorded = result.requirement("Renamed requirement").unwrap();
        assert_eq!(
            recorded.history[1],
            "- 2026-12-03 · renamed · plan d834ee41 \"Remove Laya from Mnemo\" · from Modify me · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo/)"
        );
        assert_eq!(previous.len(), 1);
        assert_eq!(previous[0].name, "Modify me");
        // Recording the rename drops the verbatim block, so the new History
        // line renders instead of the untouched original.
        assert!(recorded.original.is_none());
        assert!(result
            .render()
            .contains("### Requirement: Renamed requirement"));
    }

    #[test]
    fn removed_requirement_moves_to_removed_section_with_reason_and_history() {
        let original = Spec::parse(RECORDED_BASE).unwrap();
        let mut change = delta();
        change.removed.push(RemovedRequirement {
            requirement: "Modify me".to_string(),
            reason: "The behavior was retired.".to_string(),
        });

        let (result, previous) = apply_recorded(Some(&original), &change, &provenance()).unwrap();
        assert!(result.requirement("Modify me").is_none());
        let rendered = result.render();
        assert!(rendered.contains("## Removed Requirements"), "{rendered}");
        assert!(
            rendered.contains(
                "### Modify me\nRemoved 2026-12-03 by plan d834ee41 \"Remove Laya from Mnemo\": The behavior was retired. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo/)"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains("**Why:** The old rule kept the contract stable."),
            "{rendered}"
        );
        assert!(
            rendered.contains("- 2026-11-01 · added · plan aaaa1111 \"First cut\""),
            "{rendered}"
        );
        assert_eq!(previous.len(), 1);
        assert_eq!(previous[0].name, "Modify me");

        // The ledger is an ordinary extra section: the parser keeps it and its
        // entries stay out of the requirements.
        let reparsed = Spec::parse(&rendered).unwrap();
        assert!(reparsed.requirement("Modify me").is_none());
        assert_eq!(reparsed.render(), rendered);

        // A later close appends to the existing section.
        let mut again = delta();
        again.removed.push(RemovedRequirement {
            requirement: "Keep me".to_string(),
            reason: "Also retired.".to_string(),
        });
        let (result, _) = apply_recorded(Some(&reparsed), &again, &provenance()).unwrap();
        let twice = result.render();
        assert_eq!(twice.matches("## Removed Requirements").count(), 1, "{twice}");
        assert!(twice.contains("### Keep me\nRemoved "), "{twice}");
    }

    /// A requirement whose Decisions bullet and History line both wrap.
    const WRAPPED_BASE: &str = "# dispatch-routing\n\n## Purpose\nRouting behavior.\n\n## Requirements\n\n### Requirement: Modify me\nThe system SHALL preserve the contract.\n\n**Why:** The old rule kept the contract stable.\n\n**Decisions:**\n- Keep the requirement small,\n  which keeps the review short onto a second line\n\n**History:**\n- 2026-11-01 · added · plan aaaa1111 \"First cut\" · a note that wraps\n  onto a second line as a wrapped tail · [change](../../changes/archive/2026-11-01-aaaa1111-first-cut/)\n\n#### Scenario: Contract exercised\n- **WHEN** the contract is exercised\n- **THEN** the behavior is observable\n";

    #[test]
    fn wrapped_decision_and_history_bullets_survive_a_modify() {
        let original = Spec::parse(WRAPPED_BASE).unwrap();
        let before = &original.requirements()[0];
        assert_eq!(
            before.decisions,
            ["Keep the requirement small,\n  which keeps the review short onto a second line"]
        );
        assert_eq!(
            before.history,
            ["- 2026-11-01 · added · plan aaaa1111 \"First cut\" · a note that wraps\n  onto a second line as a wrapped tail · [change](../../changes/archive/2026-11-01-aaaa1111-first-cut/)"]
        );

        // A MODIFIED close whose why and decisions are empty keeps the old
        // blocks, wrapped continuation lines included.
        let mut change = delta();
        let mut modified = requirement("Modify me");
        modified.text = "The system MUST preserve the contract, revision two.".to_string();
        modified.change = "tightened the rule".to_string();
        change.modified.push(modified);
        let (result, _) = apply_recorded(Some(&original), &change, &provenance()).unwrap();
        let recorded = result.requirement("Modify me").unwrap();
        assert_eq!(recorded.decisions, before.decisions);
        assert_eq!(recorded.history[0], before.history[0]);
        let rendered = result.render();
        assert!(rendered.contains("onto a second line"), "{rendered}");
        assert!(rendered.contains("wrapped tail"), "{rendered}");
        // The continuation keeps its indentation and parses back unchanged.
        assert!(
            rendered.contains("\n  which keeps the review short onto a second line\n"),
            "{rendered}"
        );
        let reparsed = Spec::parse(&rendered).unwrap();
        let reparsed = reparsed.requirement("Modify me").unwrap();
        assert_eq!(reparsed.decisions, recorded.decisions);
        assert_eq!(reparsed.history, recorded.history);
    }

    #[test]
    fn retried_close_after_partial_write_adds_no_second_history_line() {
        let original = Spec::parse(RECORDED_BASE).unwrap();
        let mut change = delta();
        let mut modified = requirement("Modify me");
        modified.text = "The system MUST preserve the contract, revision two.".to_string();
        modified.change = "tightened the rule".to_string();
        change.modified.push(modified);

        let (applied, first_previous) =
            apply_recorded(Some(&original), &change, &provenance()).unwrap();
        assert_eq!(first_previous.len(), 1);
        // The retry sees the already-changed spec: no second History line and
        // no snapshot of the intermediate text.
        let (retried, second_previous) =
            apply_recorded(Some(&applied), &change, &provenance()).unwrap();
        assert!(
            second_previous.is_empty(),
            "a retried close records no previous snapshot"
        );
        let history = &retried.requirement("Modify me").unwrap().history;
        assert_eq!(
            history
                .iter()
                .filter(|line| line.contains("· modified ·"))
                .count(),
            1,
            "{history:?}"
        );
        assert_eq!(retried.render(), applied.render());
    }

    #[test]
    fn retried_rename_adds_no_second_history_line() {
        let original = Spec::parse(RECORDED_BASE).unwrap();
        let mut change = delta();
        change.renamed.push(RenamedRequirement {
            from: "Modify me".to_string(),
            to: "Renamed requirement".to_string(),
        });

        let (applied, first_previous) =
            apply_recorded(Some(&original), &change, &provenance()).unwrap();
        assert_eq!(first_previous.len(), 1);
        let (retried, second_previous) =
            apply_recorded(Some(&applied), &change, &provenance()).unwrap();
        assert!(second_previous.is_empty(), "no intermediate snapshot");
        let history = &retried.requirement("Renamed requirement").unwrap().history;
        assert_eq!(
            history
                .iter()
                .filter(|line| line.contains("· renamed ·"))
                .count(),
            1,
            "{history:?}"
        );
        assert_eq!(retried.render(), applied.render());
    }

    #[test]
    fn second_modify_changing_only_why_applies() {
        let original = Spec::parse(RECORDED_BASE).unwrap();
        // Both deltas carry the same text, scenarios and note, so they build
        // the same History line and only the reasoning differs.
        let mut first = delta();
        let mut first_requirement = requirement("Modify me");
        first_requirement.text = "The system MUST preserve the contract, revision two.".to_string();
        first_requirement.why = "The first reason.".to_string();
        first_requirement.decisions = vec!["First decision".to_string()];
        first_requirement.change = "same note".to_string();
        first.modified.push(first_requirement);
        let mut second = delta();
        let mut second_requirement = requirement("Modify me");
        second_requirement.text = "The system MUST preserve the contract, revision two.".to_string();
        second_requirement.why = "A better reason the first delta could not state.".to_string();
        second_requirement.decisions = vec!["First decision".to_string()];
        second_requirement.change = "same note".to_string();
        second.modified.push(second_requirement);

        let (applied, _) = apply_recorded(Some(&original), &first, &provenance()).unwrap();
        let (result, previous) = apply_recorded(Some(&applied), &second, &provenance()).unwrap();
        let recorded = result.requirement("Modify me").unwrap();
        assert_eq!(
            recorded.why,
            "A better reason the first delta could not state."
        );
        assert_eq!(
            recorded
                .history
                .iter()
                .filter(|line| line.contains("· modified ·"))
                .count(),
            2,
            "{:?}",
            recorded.history
        );
        assert_eq!(previous.len(), 1, "the second revision is a real change");

        // A third delta that changes only the decisions applies too.
        let mut third = delta();
        let mut third_requirement = requirement("Modify me");
        third_requirement.text = "The system MUST preserve the contract, revision two.".to_string();
        third_requirement.why = "A better reason the first delta could not state.".to_string();
        third_requirement.decisions = vec!["Second decision".to_string()];
        third_requirement.change = "same note".to_string();
        third.modified.push(third_requirement);
        let (result, _) = apply_recorded(Some(&result), &third, &provenance()).unwrap();
        let recorded = result.requirement("Modify me").unwrap();
        assert_eq!(recorded.decisions, ["Second decision"]);
        assert_eq!(
            recorded
                .history
                .iter()
                .filter(|line| line.contains("· modified ·"))
                .count(),
            3,
            "{:?}",
            recorded.history
        );
    }

    /// A History block whose first line is not a bullet.
    const PRE_BULLET_HISTORY_BASE: &str = "# dispatch-routing\n\n## Purpose\nRouting behavior.\n\n## Requirements\n\n### Requirement: Modify me\nThe system SHALL preserve the contract.\n\n**History:**\n  backfilled from the old ledger\n- 2026-11-01 · added · plan aaaa1111 \"First cut\" · [change](../../changes/archive/2026-11-01-aaaa1111-first-cut/)\n\n#### Scenario: Contract exercised\n- **WHEN** the contract is exercised\n- **THEN** the behavior is observable\n";

    #[test]
    fn history_line_before_the_first_bullet_survives_a_modify() {
        let original = Spec::parse(PRE_BULLET_HISTORY_BASE).unwrap();
        let before = &original.requirements()[0];
        assert_eq!(before.history[0], "  backfilled from the old ledger");
        assert_eq!(before.history.len(), 2);

        let mut change = delta();
        let mut modified = requirement("Modify me");
        modified.text = "The system MUST preserve the contract, revision two.".to_string();
        change.modified.push(modified);
        let (result, _) = apply_recorded(Some(&original), &change, &provenance()).unwrap();
        let rendered = result.render();
        // The non-bullet line keeps its indentation and its place before the
        // first bullet, byte for byte.
        assert!(
            rendered.contains("\n**History:**\n  backfilled from the old ledger\n- 2026-11-01 · added"),
            "{rendered}"
        );
        let reparsed = Spec::parse(&rendered).unwrap();
        assert_eq!(
            reparsed.requirement("Modify me").unwrap().history[0],
            "  backfilled from the old ledger"
        );
    }

    #[test]
    fn history_line_keeps_a_quoted_title_verbatim() {
        let provenance = Provenance {
            date: "2026-12-03".to_string(),
            plan_id: "d834ee41".to_string(),
            plan_title: "Say \"yes\" to the middle dot · and more".to_string(),
            archive_link: "../../changes/archive/x/".to_string(),
        };
        assert_eq!(
            history_line(&provenance, "added", ""),
            "- 2026-12-03 · added · plan d834ee41 \"Say \"yes\" to the middle dot · and more\" · [change](../../changes/archive/x/)"
        );
    }

    #[test]
    fn delta_json_accepts_why_decisions_change_and_ignores_history() {
        let json = r#"{"capability":"dispatch-routing","added":[{"requirement":"Labels","text":"The system SHALL store labels.","why":"A missing label skews the kNN.","decisions":["Keep it small"],"change":"first cut","history":["- forged line"],"scenarios":[{"name":"Store","when":["a label is written"],"then":["it is stored"]}]}]}"#;
        let change: Delta = serde_json::from_str(json).unwrap();
        let requirement = &change.added[0];
        assert_eq!(requirement.why, "A missing label skews the kNN.");
        assert_eq!(requirement.decisions, ["Keep it small"]);
        assert_eq!(requirement.change, "first cut");
        assert!(
            requirement.history.is_empty(),
            "a delta can never supply history"
        );
        let text = serde_json::to_string(&change).unwrap();
        assert!(!text.contains("history"), "{text}");
    }

    fn revised(name: &str, text: &str, change: &str, because: &str) -> Requirement {
        let mut requirement = requirement(name);
        requirement.text = text.to_string();
        requirement.change = change.to_string();
        requirement.revised_because = because.to_string();
        requirement
    }

    #[test]
    fn consolidate_collapses_three_versions_into_first_with_two_superseded_decisions() {
        let mut created = delta();
        let mut first = requirement("Turret aggro");
        first.text = "The system SHALL target the engineer first.".to_string();
        first.change = "first cut".to_string();
        first.why = "Engineers keep the base alive.".to_string();
        created.added.push(first);

        let mut second = delta();
        let mut most_damage = revised(
            "Turret aggro",
            "The system SHALL target the enemy dealing the most damage.",
            "most damage wins",
            "engineer-first ignored enemy raids",
        );
        most_damage.decisions = vec!["Keep the target choice on the tower".to_string()];
        second.modified.push(most_damage);

        let mut third = delta();
        let mut weighted = revised(
            "Turret aggro",
            "The system SHALL target by a damage-weighted chance.",
            "damage-weighted chance",
            "most-damage-wins was too bursty",
        );
        weighted.why = "A weighted chance spreads fire.".to_string();
        weighted.decisions = vec!["Weight by damage dealt".to_string()];
        third.modified.push(weighted);

        let (consolidated, superseded) =
            consolidate_revisions(&[created, second, third], "abcd1234");
        assert_eq!(consolidated.len(), 1);
        assert_eq!(consolidated[0].added.len(), 1);
        assert!(consolidated[0].modified.is_empty());
        let only = &consolidated[0].added[0];
        assert_eq!(only.text, "The system SHALL target by a damage-weighted chance.");
        assert_eq!(only.change, "damage-weighted chance (revised during plan)");
        assert_eq!(only.why, "A weighted chance spreads fire.");
        assert_eq!(
            only.decisions,
            [
                "Weight by damage dealt",
                "Superseded during plan abcd1234: \"The system SHALL target the engineer first.\" — rejected because engineer-first ignored enemy raids",
                "Superseded during plan abcd1234: \"The system SHALL target the enemy dealing the most damage.\" — rejected because most-damage-wins was too bursty",
            ]
        );
        assert_eq!(superseded.len(), 1);
        assert_eq!(superseded[0].capability, "dispatch-routing");
        assert_eq!(superseded[0].requirement, "Turret aggro");
        assert_eq!(
            superseded[0].versions,
            [
                (
                    "The system SHALL target the engineer first.".to_string(),
                    "engineer-first ignored enemy raids".to_string(),
                ),
                (
                    "The system SHALL target the enemy dealing the most damage.".to_string(),
                    "most-damage-wins was too bursty".to_string(),
                ),
            ]
        );
    }

    #[test]
    fn consolidate_keeps_added_operation_when_later_modified() {
        let mut created = delta();
        created.added.push(requirement("Turret aggro"));
        let mut second = delta();
        second.modified.push(revised(
            "Turret aggro",
            "The system SHALL target the closest enemy.",
            "",
            "the engineer-first rule was unfair",
        ));

        let (consolidated, superseded) = consolidate_revisions(&[created, second], "abcd1234");
        assert_eq!(consolidated.len(), 1);
        assert_eq!(consolidated[0].added.len(), 1);
        assert!(consolidated[0].modified.is_empty());
        assert_eq!(
            consolidated[0].added[0].text,
            "The system SHALL target the closest enemy."
        );
        assert_eq!(
            consolidated[0].added[0].change,
            "revised during plan",
            "a revision chain with no change note still names the revision"
        );
        assert_eq!(superseded.len(), 1);
    }

    #[test]
    fn consolidate_leaves_renamed_requirement_alone() {
        let mut created = delta();
        created.added.push(requirement("Old name"));
        let mut second = delta();
        second.modified.push(revised(
            "Old name",
            "The system SHALL keep the new rule.",
            "second cut",
            "the first rule was wrong",
        ));
        let mut rename = delta();
        rename.renamed.push(RenamedRequirement {
            from: "Old name".to_string(),
            to: "New name".to_string(),
        });

        let (consolidated, superseded) =
            consolidate_revisions(&[created, second, rename], "abcd1234");
        assert_eq!(consolidated.len(), 3);
        assert_eq!(consolidated[0].added.len(), 1);
        assert_eq!(consolidated[1].modified.len(), 1);
        assert_eq!(
            consolidated[1].modified[0].revised_because,
            "the first rule was wrong"
        );
        assert!(superseded.is_empty());
    }

    #[test]
    fn summary_lines_use_plain_words() {
        let mut change = delta();
        let mut added = requirement("Turret aggro");
        added.change = "first cut".to_string();
        change.added.push(added);
        change.modified.push(requirement("Den spawning"));
        change.removed.push(RemovedRequirement {
            requirement: "Old rule".to_string(),
            reason: "replaced".to_string(),
        });
        change.renamed.push(RenamedRequirement {
            from: "A".to_string(),
            to: "B".to_string(),
        });

        assert_eq!(
            summary_lines(&[change]),
            [
                "added \"Turret aggro\" — first cut",
                "modified \"Den spawning\"",
                "removed \"Old rule\"",
                "renamed \"A\" → \"B\"",
            ]
        );
    }
}

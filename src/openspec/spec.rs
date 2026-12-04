// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Parser and renderer for OpenSpec `spec.md` files.
//!
//! A requirement is its normative text plus optional `**Why:**`,
//! `**Decisions:**` and `**History:**` blocks, in that order, between the text
//! and the first scenario. Only the normative part is [`Requirement::text`];
//! the reasoning and revision history come from `why`, `decisions` and
//! `history`. Removed requirements stay visible with their reason and history
//! in a trailing `## Removed Requirements` section, an ordinary extra section
//! the parser keeps verbatim.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A parsed OpenSpec current-state specification.
///
/// The original document is retained so parsing and rendering a well-formed
/// file is byte-stable, including unknown sections and line endings. Applying
/// a delta switches to the canonical renderer; unknown `##` sections are still
/// copied verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    capability: String,
    purpose: String,
    requirements: Vec<Requirement>,
    extra_sections: Vec<String>,
    original: Option<String>,
}

/// One OpenSpec requirement and its acceptance scenarios.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirement {
    /// Requirement title (the JSON delta field is named `requirement`).
    #[serde(rename = "requirement", alias = "name")]
    pub name: String,
    /// Normative prose, which must contain SHALL or MUST when used in a delta.
    ///
    /// Everything before the first `**Why:**`, `**Decisions:**` or
    /// `**History:**` label, so the SHALL check, the memory indexer and the
    /// Memory tab keep reading only the rule.
    #[serde(default)]
    pub text: String,
    /// Why the rule exists: the problem it solves, the alternatives rejected.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// The decisions that shaped the rule, one per line, as free text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<String>,
    /// Raw `- ` History lines, oldest first. Read from `spec.md` only.
    ///
    /// The parser never interprets a line; a delta cannot supply history
    /// because only the closing path appends to it.
    #[serde(skip)]
    pub history: Vec<String>,
    /// One-line note describing a delta's change, used for its History entry.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub change: String,
    /// Why a later version of this plan replaced the version before it.
    ///
    /// A plan that revises a requirement it already added or modified must
    /// say what was wrong with the earlier rule. The value is never rendered
    /// into `spec.md` and never parsed from it: the close turns it into the
    /// `Superseded during plan` Decisions line of the surviving version.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub revised_because: String,
    /// Acceptance scenarios belonging to the requirement.
    #[serde(default)]
    pub scenarios: Vec<Scenario>,
    /// Original Markdown block, retained for lossless rendering.
    #[serde(skip)]
    pub(crate) original: Option<String>,
}

/// Label line opening a requirement's Why block.
const WHY_LABEL: &str = "**Why:**";
/// Label line opening a requirement's Decisions block.
const DECISIONS_LABEL: &str = "**Decisions:**";
/// Label line opening a requirement's History block.
const HISTORY_LABEL: &str = "**History:**";
/// Heading of the trailing section that keeps removed requirements visible.
const REMOVED_SECTION: &str = "## Removed Requirements";
/// Heading of the trailing section that records one line per plan.
pub const SPEC_HISTORY_SECTION: &str = "## History";

/// One OpenSpec scenario. `AND` bullets are retained in their own list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scenario {
    /// Scenario title.
    pub name: String,
    /// Values of the scenario's WHEN bullets.
    #[serde(default)]
    pub when: Vec<String>,
    /// Values of the scenario's THEN bullets.
    #[serde(default)]
    pub then: Vec<String>,
    /// Values of additional AND bullets.
    #[serde(default)]
    pub and: Vec<String>,
}

/// Structural errors in an OpenSpec `spec.md` document.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SpecError {
    /// The level-one capability heading is absent or empty.
    #[error("spec is missing a non-empty '# <Capability>' heading")]
    MissingCapability,
    /// The required Purpose section is absent.
    #[error("spec '{capability}' is missing its '## Purpose' section")]
    MissingPurpose { capability: String },
    /// The required Requirements section is absent.
    #[error("spec '{capability}' is missing its '## Requirements' section")]
    MissingRequirements { capability: String },
    /// A required level-two section occurs more than once.
    #[error("spec '{capability}' has duplicate '## {section}' sections")]
    DuplicateSection { capability: String, section: String },
    /// A requirement heading has no name.
    #[error("spec '{capability}' has an empty requirement name")]
    EmptyRequirementName { capability: String },
    /// Requirement names are the identity used by deltas and must be unique.
    #[error("spec '{capability}' has duplicate requirement '{requirement}'")]
    DuplicateRequirement {
        capability: String,
        requirement: String,
    },
}

impl Spec {
    /// Parse an OpenSpec `spec.md` document.
    pub fn parse(text: &str) -> Result<Self, SpecError> {
        // Windows tools write a UTF-8 byte-order mark (PowerShell 5's
        // `Set-Content -Encoding utf8` does); one leading U+FEFF must not
        // hide the `# <Capability>` heading. Only the very first character is
        // dropped, and every offset below is relative to the stripped text.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let lines = markdown_lines(text);
        let title = lines
            .iter()
            .find(|line| line.text.starts_with("# ") && !line.text.starts_with("## "))
            .ok_or(SpecError::MissingCapability)?;
        let capability = title.text[2..].trim().to_string();
        if capability.is_empty() {
            return Err(SpecError::MissingCapability);
        }

        let purpose = unique_section(&lines, &capability, "Purpose")?;
        let requirements = unique_section(&lines, &capability, "Requirements")?;
        let purpose = purpose.ok_or_else(|| SpecError::MissingPurpose {
            capability: capability.clone(),
        })?;
        let requirements = requirements.ok_or_else(|| SpecError::MissingRequirements {
            capability: capability.clone(),
        })?;
        if purpose.start > requirements.start {
            return Err(SpecError::MissingRequirements { capability });
        }

        let purpose_end = next_level_two(&lines, purpose.line_index + 1)
            .map(|line| line.start)
            .unwrap_or(text.len());
        let purpose_text = text[purpose.body_start..purpose_end].trim().to_string();

        let requirements_end = next_level_two(&lines, requirements.line_index + 1)
            .map(|line| line.start)
            .unwrap_or(text.len());
        let mut parsed_requirements = Vec::new();
        let mut names = HashSet::new();
        for (index, line) in lines.iter().enumerate() {
            if line.start < requirements.body_start || line.start >= requirements_end {
                continue;
            }
            let Some(name) = line.text.strip_prefix("### Requirement: ") else {
                continue;
            };
            let name = name.trim();
            if name.is_empty() {
                return Err(SpecError::EmptyRequirementName { capability });
            }
            if !names.insert(name.to_string()) {
                return Err(SpecError::DuplicateRequirement {
                    capability,
                    requirement: name.to_string(),
                });
            }
            let end = lines[index + 1..]
                .iter()
                .find(|next| {
                    next.start < requirements_end
                        && (next.text.starts_with("### ") || next.text.starts_with("## "))
                })
                .map(|next| next.start)
                .unwrap_or(requirements_end);
            let original = text[line.start..end].to_string();
            parsed_requirements.push(Requirement::parse_block(name, &original));
        }

        let mut extra_sections = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if !line.text.starts_with("## ") || line.text.starts_with("### ") {
                continue;
            }
            if line.start == purpose.start || line.start == requirements.start {
                continue;
            }
            let end = lines[index + 1..]
                .iter()
                .find(|next| next.text.starts_with("## ") && !next.text.starts_with("### "))
                .map(|next| next.start)
                .unwrap_or(text.len());
            extra_sections.push(text[line.start..end].to_string());
        }

        Ok(Self {
            capability,
            purpose: purpose_text,
            requirements: parsed_requirements,
            extra_sections,
            original: Some(text.to_string()),
        })
    }

    /// Create an empty specification for a previously unknown capability.
    pub fn new(capability: impl Into<String>) -> Self {
        Self {
            capability: capability.into(),
            purpose: String::new(),
            requirements: Vec::new(),
            extra_sections: Vec::new(),
            original: None,
        }
    }

    /// Capability name from the level-one heading.
    pub fn capability(&self) -> &str {
        &self.capability
    }

    /// Purpose prose without the `## Purpose` heading.
    pub fn purpose(&self) -> &str {
        &self.purpose
    }

    /// Requirements in document order.
    pub fn requirements(&self) -> &[Requirement] {
        &self.requirements
    }

    /// Find a requirement by its exact, case-sensitive name.
    pub fn requirement(&self, name: &str) -> Option<&Requirement> {
        self.requirements.iter().find(|req| req.name == name)
    }

    /// Render the specification as OpenSpec Markdown.
    ///
    /// A specification that was not changed by a delta renders byte-identical
    /// to its input. Reassembly from parts normalizes the spacing around each
    /// block instead: a requirement's retained Markdown carries the blank line
    /// that separated it from the next heading, so the trailing whitespace is
    /// trimmed and exactly one newline re-added — otherwise every merge would
    /// add another blank line before each preserved requirement.
    pub fn render(&self) -> String {
        if let Some(original) = &self.original {
            return original.clone();
        }
        let mut out = format!("# {}\n\n## Purpose\n", self.capability);
        if !self.purpose.is_empty() {
            out.push_str(self.purpose.trim());
            out.push('\n');
        }
        out.push_str("\n## Requirements\n");
        for requirement in &self.requirements {
            out.push('\n');
            out.push_str(requirement.render().trim_end());
            out.push('\n');
        }
        for section in &self.extra_sections {
            if !out.ends_with("\n\n") {
                out.push('\n');
            }
            out.push_str(section.trim_end());
            out.push('\n');
        }
        out
    }

    pub(crate) fn rename_requirement(&mut self, from: &str, to: &str) {
        if let Some(requirement) = self.requirements.iter_mut().find(|req| req.name == from) {
            requirement.rename(to);
        }
        self.original = None;
    }

    pub(crate) fn remove_requirement(&mut self, name: &str) {
        self.requirements.retain(|req| req.name != name);
        self.original = None;
    }

    pub(crate) fn replace_requirement(&mut self, name: &str, replacement: Requirement) {
        if let Some(requirement) = self.requirements.iter_mut().find(|req| req.name == name) {
            *requirement = replacement;
        }
        self.original = None;
    }

    pub(crate) fn add_requirement(&mut self, requirement: Requirement) {
        self.requirements.push(requirement);
        self.original = None;
    }

    /// Append one entry to the `## Removed Requirements` section, creating it
    /// at the end of the document when the capability has none yet.
    ///
    /// The section is an ordinary extra `##` section, kept verbatim by the
    /// parser, so a removed requirement stays visible with its reason, its
    /// last Why and its History instead of disappearing from the spec.
    pub(crate) fn add_removed_requirement(&mut self, entry: &str) {
        let entry = entry.trim_end();
        match self
            .extra_sections
            .iter()
            .position(|section| is_removed_section(section))
        {
            Some(index) => {
                let section = self.extra_sections[index].trim_end().to_string();
                self.extra_sections[index] = format!("{section}\n\n{entry}\n");
            }
            None => self
                .extra_sections
                .push(format!("{REMOVED_SECTION}\n\n{entry}\n")),
        }
        self.original = None;
    }

    /// Body of one prose section, trimmed: `Purpose` or another `##` title.
    ///
    /// The heading line is not part of the body, so the value can be handed
    /// straight back to [`Spec::replace_section`]. A section that does not
    /// exist yields `None`; `Purpose` always exists.
    pub fn section(&self, title: &str) -> Option<String> {
        let title = section_key(title);
        if title == "Purpose" {
            return Some(self.purpose.clone());
        }
        if title.is_empty() {
            return None;
        }
        self.extra_sections
            .iter()
            .find(|section| section_title(section) == Some(title))
            .map(|section| section_body(section.as_str()))
    }

    /// Replace the whole body of one prose section, returning the old body.
    ///
    /// `title` is `Purpose` or the title of another `##` section; a missing
    /// section is created in front of the removed-requirements ledger and the
    /// spec-level History, so those keep closing the document. The sections
    /// the delta path owns — `Requirements`, `History` and
    /// `Removed Requirements` — are refused: a change there needs a delta, not
    /// a prose replacement.
    pub fn replace_section(&mut self, title: &str, body: &str) -> Result<Option<String>, String> {
        let title = section_key(title);
        if title.is_empty() {
            return Err("a section edit needs a non-empty section title".to_string());
        }
        if matches!(
            title,
            "Requirements" | "History" | "Removed Requirements"
        ) {
            return Err(format!(
                "spec section '{title}' is maintained by requirement changes, not by a section edit"
            ));
        }
        let body = body.trim();
        self.original = None;
        if title == "Purpose" {
            let old = std::mem::replace(&mut self.purpose, body.to_string());
            return Ok(Some(old));
        }
        if let Some(index) = self
            .extra_sections
            .iter()
            .position(|section| section_title(section) == Some(title))
        {
            let old = section_body(&self.extra_sections[index]);
            self.extra_sections[index] = render_section(title, body);
            return Ok(Some(old));
        }
        let at = self
            .extra_sections
            .iter()
            .position(|section| is_removed_section(section) || is_history_section(section))
            .unwrap_or(self.extra_sections.len());
        self.extra_sections.insert(at, render_section(title, body));
        Ok(None)
    }

    /// The `- ` lines of the spec-level `## History` section, oldest first.
    pub fn history(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for section in &self.extra_sections {
            if !is_history_section(section) {
                continue;
            }
            for line in section.lines().skip(1) {
                let line = line.trim_end();
                if line.trim_start().starts_with("- ") {
                    lines.push(line.to_string());
                }
            }
        }
        lines
    }

    /// Append one line to the spec-level `## History` section.
    ///
    /// The section is created when the capability has none and moved to the
    /// end when it is not last, so History always closes `spec.md` however the
    /// extra sections were ordered before.
    pub fn append_history(&mut self, line: &str) {
        let line = line.trim();
        let existing = self
            .extra_sections
            .iter()
            .position(|section| is_history_section(section.as_str()))
            .map(|index| self.extra_sections.remove(index));
        let mut section = existing
            .map(|section| section.trim_end().to_string())
            .unwrap_or_else(|| SPEC_HISTORY_SECTION.to_string());
        if !line.is_empty() {
            if section == SPEC_HISTORY_SECTION {
                section.push_str("\n\n");
            } else {
                section.push('\n');
            }
            section.push_str(line);
        }
        section.push('\n');
        self.extra_sections.push(section);
        self.original = None;
    }

    /// Whether any History line or removed-requirements entry names this plan.
    ///
    /// The spec-level `## History` and every requirement's `**History:**`
    /// block count, so a capability this plan already touched is recognised
    /// whichever place recorded it.
    pub fn has_history_for(&self, plan_id: &str) -> bool {
        let needle = format!("plan {plan_id} ");
        if self.history().iter().any(|line| line.contains(&needle)) {
            return true;
        }
        if self
            .requirements
            .iter()
            .any(|requirement| requirement.history.iter().any(|line| line.contains(&needle)))
        {
            return true;
        }
        self.extra_sections
            .iter()
            .filter(|section| is_removed_section(section))
            .any(|section| section.contains(&needle))
    }
}

/// Whether an unknown `##` section is the removed-requirements ledger.
fn is_removed_section(section: &str) -> bool {
    section.lines().next().map(str::trim_end) == Some(REMOVED_SECTION)
}

/// Whether an unknown `##` section is the spec-level History.
fn is_history_section(section: &str) -> bool {
    section_title(section) == Some("History")
}

/// A section title without an optional `## ` prefix and surrounding spaces.
fn section_key(title: &str) -> &str {
    title
        .trim()
        .strip_prefix("## ")
        .unwrap_or(title.trim())
        .trim_end()
}

/// Title of a stored extra section: its heading line without the `## `.
fn section_title(section: &str) -> Option<&str> {
    section
        .lines()
        .next()?
        .trim_end()
        .strip_prefix("## ")
        .map(str::trim_end)
}

/// Body of a stored extra section: everything after its heading line, trimmed.
fn section_body(section: &str) -> String {
    section
        .split_once('\n')
        .map(|(_, body)| body.trim().to_string())
        .unwrap_or_default()
}

/// Render one extra `##` section with a blank line after its heading.
fn render_section(title: &str, body: &str) -> String {
    let body = body.trim();
    if body.is_empty() {
        format!("## {title}\n")
    } else {
        format!("## {title}\n\n{body}\n")
    }
}

impl Requirement {
    /// Construct a requirement for an ADDED or MODIFIED delta.
    ///
    /// A delta carries the requirement's rule and scenarios; its `why`,
    /// `decisions` and `change` are set by the caller, and its `history` is
    /// always empty because the closing path owns the History block.
    pub fn new(name: impl Into<String>, text: impl Into<String>, scenarios: Vec<Scenario>) -> Self {
        Self {
            name: name.into(),
            text: text.into(),
            why: String::new(),
            decisions: Vec::new(),
            history: Vec::new(),
            change: String::new(),
            revised_because: String::new(),
            scenarios,
            original: None,
        }
    }

    fn parse_block(name: &str, original: &str) -> Self {
        let lines = markdown_lines(original);
        let first_scenario = lines
            .iter()
            .position(|line| line.text.starts_with("#### Scenario: "));
        // The labelled blocks may only precede the first scenario; a label
        // anywhere else belongs to scenario prose and is not interpreted.
        let limit = first_scenario.unwrap_or(lines.len());
        let why_label = (0..limit).find(|&index| lines[index].text.starts_with(WHY_LABEL));
        let decisions_label = (0..limit).find(|&index| lines[index].text.starts_with(DECISIONS_LABEL));
        let history_label = (0..limit).find(|&index| lines[index].text.starts_with(HISTORY_LABEL));
        let mut label_starts: Vec<usize> = [why_label, decisions_label, history_label]
            .into_iter()
            .flatten()
            .collect();
        label_starts.sort_unstable();
        let text_end = label_starts
            .first()
            .copied()
            .or(first_scenario)
            .map(|index| lines[index].start)
            .unwrap_or(original.len());
        // A block runs from its label line to the next label line or the first
        // scenario, so the blank lines between paragraphs stay inside it.
        let block_end = |label: usize| {
            label_starts
                .iter()
                .copied()
                .find(|&index| index > label)
                .or(first_scenario)
                .unwrap_or(lines.len())
        };
        // The block starts after the `### Requirement:` heading line.
        let body_start = lines.first().map(|line| line.end).unwrap_or(0);
        let text = original[body_start..text_end].trim().to_string();
        let why = why_label
            .map(|label| labelled_text(&lines, label, block_end(label), WHY_LABEL))
            .unwrap_or_default();
        let decisions: Vec<String> = decisions_label
            .map(|label| {
                bullet_entries(&lines, label, block_end(label), DECISIONS_LABEL, false)
            })
            .unwrap_or_default();
        let history: Vec<String> = history_label
            .map(|label| bullet_entries(&lines, label, block_end(label), HISTORY_LABEL, true))
            .unwrap_or_default();
        let mut scenarios = Vec::new();
        if let Some(first) = first_scenario {
            for (relative, line) in lines[first..].iter().enumerate() {
                let Some(scenario_name) = line.text.strip_prefix("#### Scenario: ") else {
                    continue;
                };
                let index = first + relative;
                let end = lines[index + 1..]
                    .iter()
                    .find(|next| next.text.starts_with("#### "))
                    .map(|next| next.start)
                    .unwrap_or(original.len());
                scenarios.push(Scenario::parse_block(
                    scenario_name.trim(),
                    &original[line.end..end],
                ));
            }
        }
        Self {
            name: name.to_string(),
            text,
            why,
            decisions,
            history,
            change: String::new(),
            revised_because: String::new(),
            scenarios,
            original: Some(original.to_string()),
        }
    }

    fn rename(&mut self, to: &str) {
        self.name = to.to_string();
        if let Some(original) = &self.original {
            let first_end = original.find('\n').map(|i| i + 1).unwrap_or(original.len());
            let (heading, body) = original.split_at(first_end);
            let ending = if heading.ends_with("\r\n") {
                "\r\n"
            } else if heading.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            self.original = Some(format!("### Requirement: {to}{ending}{body}"));
        }
    }

    /// Render one requirement block in canonical OpenSpec form.
    ///
    /// The rule comes first, then the Why, Decisions and History blocks in
    /// that order (`render_reasoning`), then the scenarios. A block that is
    /// empty is omitted, so a requirement without labels renders exactly as it
    /// did before they existed. A requirement that kept its `original` still
    /// renders verbatim.
    pub fn render(&self) -> String {
        if let Some(original) = &self.original {
            return original.clone();
        }
        let mut out = format!("### Requirement: {}\n", self.name);
        if !self.text.trim().is_empty() {
            out.push_str(self.text.trim());
            out.push('\n');
        }
        out.push_str(&self.render_reasoning());
        for scenario in &self.scenarios {
            out.push('\n');
            out.push_str(&scenario.render());
        }
        out
    }

    /// Why, Decisions and History blocks in canonical form, in that order.
    ///
    /// Each non-empty block starts with the blank line that separates it from
    /// the previous one; callers reuse the individual blocks when a place needs
    /// only some of them (the removed-requirements ledger keeps Why and
    /// History but not Decisions).
    pub(crate) fn render_reasoning(&self) -> String {
        [
            self.render_why_block(),
            self.render_decisions_block(),
            self.render_history_block(),
        ]
        .concat()
    }

    /// The `**Why:**` block, or an empty string when the requirement has none.
    pub(crate) fn render_why_block(&self) -> String {
        let why = self.why.trim();
        if why.is_empty() {
            String::new()
        } else {
            format!("\n{WHY_LABEL} {why}\n")
        }
    }

    /// The `**Decisions:**` block, or an empty string without decisions.
    pub(crate) fn render_decisions_block(&self) -> String {
        let decisions: Vec<&str> = self
            .decisions
            .iter()
            .map(|decision| decision.trim())
            .filter(|decision| !decision.is_empty())
            .collect();
        if decisions.is_empty() {
            return String::new();
        }
        let mut out = format!("\n{DECISIONS_LABEL}\n");
        for decision in decisions {
            out.push_str("- ");
            out.push_str(decision);
            out.push('\n');
        }
        out
    }

    /// The `**History:**` block, each stored line kept as it was written.
    pub(crate) fn render_history_block(&self) -> String {
        let history: Vec<&str> = self
            .history
            .iter()
            .map(|line| line.trim_end())
            .filter(|line| !line.trim().is_empty())
            .collect();
        if history.is_empty() {
            return String::new();
        }
        let mut out = format!("\n{HISTORY_LABEL}\n");
        for line in history {
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

impl Scenario {
    /// Construct a scenario with WHEN, THEN, and optional AND bullets.
    pub fn new(
        name: impl Into<String>,
        when: Vec<String>,
        then: Vec<String>,
        and: Vec<String>,
    ) -> Self {
        Self {
            name: name.into(),
            when,
            then,
            and,
        }
    }

    fn parse_block(name: &str, body: &str) -> Self {
        let mut scenario = Self {
            name: name.to_string(),
            ..Self::default()
        };
        // 0 = WHEN, 1 = THEN, 2 = AND. Keeping only the kind and index
        // avoids holding a mutable borrow of one list while parsing the next.
        let mut current: Option<(u8, usize)> = None;
        for line in body.lines() {
            let trimmed = line.trim();
            let parsed = trimmed
                .strip_prefix("- **WHEN**")
                .map(|value| (0, value))
                .or_else(|| trimmed.strip_prefix("- **THEN**").map(|value| (1, value)))
                .or_else(|| trimmed.strip_prefix("- **AND**").map(|value| (2, value)));
            if let Some((kind, value)) = parsed {
                let target = match kind {
                    0 => &mut scenario.when,
                    1 => &mut scenario.then,
                    _ => &mut scenario.and,
                };
                target.push(value.trim().to_string());
                current = Some((kind, target.len() - 1));
            } else if let Some((kind, index)) = current {
                if !trimmed.is_empty() {
                    let target = match kind {
                        0 => &mut scenario.when,
                        1 => &mut scenario.then,
                        _ => &mut scenario.and,
                    };
                    target[index].push('\n');
                    target[index].push_str(trimmed);
                }
            }
        }
        scenario
    }

    /// Render one scenario in canonical OpenSpec form.
    ///
    /// WHEN values are all written as `WHEN`. The first THEN value is written
    /// as `THEN` and every further outcome — as well as each explicit `and`
    /// value — as `AND`, the form OpenSpec uses for extra outcomes. Parsing
    /// such a bullet stores it in `and`, so the round trip is stable.
    pub fn render(&self) -> String {
        let mut out = format!("#### Scenario: {}\n", self.name);
        for value in &self.when {
            out.push_str(&format!("- **WHEN** {}\n", value.trim()));
        }
        for (index, value) in self.then.iter().enumerate() {
            let label = if index == 0 { "THEN" } else { "AND" };
            out.push_str(&format!("- **{label}** {}\n", value.trim()));
        }
        for value in &self.and {
            out.push_str(&format!("- **AND** {}\n", value.trim()));
        }
        out
    }
}

#[derive(Debug)]
struct MarkdownLine<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

fn markdown_lines(text: &str) -> Vec<MarkdownLine<'_>> {
    let mut start = 0;
    let mut lines = Vec::new();
    for part in text.split_inclusive('\n') {
        let end = start + part.len();
        lines.push(MarkdownLine {
            start,
            end,
            text: part.trim_end_matches(['\r', '\n']),
        });
        start = end;
    }
    if start < text.len() {
        lines.push(MarkdownLine {
            start,
            end: text.len(),
            text: &text[start..],
        });
    }
    lines
}

/// Entries of a `- ` block: one per bullet, each keeping the non-blank lines
/// that follow it (a wrapped bullet's continuation) as part of the entry,
/// verbatim including their indentation.
///
/// `keep_bullet` decides whether the `- ` marker stays in the entry: History
/// is kept as raw lines, Decisions as the payload after the marker. A
/// non-blank line before the first bullet opens an entry of its own, so no
/// line of the block is ever dropped.
fn bullet_entries(
    lines: &[MarkdownLine<'_>],
    label: usize,
    end: usize,
    name: &str,
    keep_bullet: bool,
) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    let head = lines[label].text.strip_prefix(name).unwrap_or("").trim();
    if !head.is_empty() {
        entries.push(head.to_string());
    }
    for line in &lines[label + 1..end] {
        if let Some(value) = line.text.strip_prefix("- ") {
            // An empty Decisions bullet carries nothing and is dropped, as it
            // always was; History keeps the raw line either way.
            if keep_bullet {
                entries.push(line.text.to_string());
            } else if !value.trim().is_empty() {
                entries.push(value.trim().to_string());
            }
        } else if !line.text.trim().is_empty() {
            match entries.last_mut() {
                Some(entry) => {
                    entry.push('\n');
                    entry.push_str(line.text);
                }
                None => entries.push(line.text.to_string()),
            }
        }
    }
    entries
}

/// Text of one labelled block: what follows the label on its own line, then
/// every line up to `end`, with the paragraphs and their blank lines intact.
fn labelled_text(lines: &[MarkdownLine<'_>], label: usize, end: usize, name: &str) -> String {
    let mut value = String::new();
    value.push_str(lines[label].text.strip_prefix(name).unwrap_or("").trim());
    for line in &lines[label + 1..end] {
        value.push('\n');
        value.push_str(line.text);
    }
    value.trim().to_string()
}

#[derive(Debug)]
struct Section {
    start: usize,
    body_start: usize,
    line_index: usize,
}

fn unique_section(
    lines: &[MarkdownLine<'_>],
    capability: &str,
    name: &str,
) -> Result<Option<Section>, SpecError> {
    let heading = format!("## {name}");
    let mut found = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.text.trim_end() == heading);
    let first = found.next();
    if found.next().is_some() {
        return Err(SpecError::DuplicateSection {
            capability: capability.to_string(),
            section: name.to_string(),
        });
    }
    Ok(first.map(|(line_index, line)| Section {
        start: line.start,
        body_start: line.end,
        line_index,
    }))
}

fn next_level_two<'a>(lines: &'a [MarkdownLine<'a>], after: usize) -> Option<&'a MarkdownLine<'a>> {
    lines[after..]
        .iter()
        .find(|line| line.text.starts_with("## ") && !line.text.starts_with("### "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REALISTIC: &str = "# Dispatch routing\n\n## Purpose\nHow Mnemo2 picks a worker's tier at dispatch.\n\n## Requirements\n\n### Requirement: Model changes are training labels\nThe system SHALL append a reroute row for every user model change.\n\n#### Scenario: Routing off\n- **WHEN** routing mode is off and the user switches a worker's model\n- **THEN** one user reroute row is appended\n- **AND** team_status shows the destination tier\n\n### Requirement: Explicit routing\nThe lead MUST be able to select a tier.\n\n#### Scenario: Selected tier\n- **WHEN** the lead selects a tier\n- **THEN** dispatch uses that tier\n\n## Compatibility notes\nThis unknown section is retained *verbatim*.\n";

    #[test]
    fn realistic_spec_round_trips_byte_for_byte() {
        let spec = Spec::parse(REALISTIC).unwrap();
        assert_eq!(spec.capability(), "Dispatch routing");
        assert_eq!(
            spec.purpose(),
            "How Mnemo2 picks a worker's tier at dispatch."
        );
        assert_eq!(spec.requirements().len(), 2);
        assert_eq!(
            spec.requirements()[0].scenarios[0].and,
            ["team_status shows the destination tier"]
        );
        assert_eq!(spec.render(), REALISTIC);
    }

    /// A requirement written before Why, Decisions and History existed.
    const UNLABELLED: &str = "# Dispatch routing\n\n## Purpose\nHow Mnemo2 picks a worker's tier at dispatch.\n\n## Requirements\n\n### Requirement: Labels\nThe system SHALL store labels.\n\n#### Scenario: Store\n- **WHEN** a label is written\n- **THEN** it is stored\n";

    /// The same requirement with all three labelled blocks.
    const LABELLED: &str = "# Dispatch routing\n\n## Purpose\nHow Mnemo2 picks a worker's tier at dispatch.\n\n## Requirements\n\n### Requirement: Labels\nThe system SHALL store labels.\n\n**Why:** A missing label silently skews the kNN.\n\nLabels live on the dispatch path because a background sweep was rejected for its delay.\n\n**Decisions:**\n- Keep the label write on the dispatch path\n- Name a DECISION memory record by title\n\n**History:**\n- 2026-12-03 · added · plan d834ee41 \"Remove Laya from Mnemo\" · first cut · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)\n\n#### Scenario: Store\n- **WHEN** a label is written\n- **THEN** it is stored\n";

    #[test]
    fn requirement_without_labels_round_trips_byte_identical() {
        let spec = Spec::parse(UNLABELLED).unwrap();
        let requirement = &spec.requirements()[0];
        assert_eq!(requirement.text, "The system SHALL store labels.");
        assert_eq!(requirement.why, "");
        assert!(requirement.decisions.is_empty());
        assert!(requirement.history.is_empty());
        assert_eq!(spec.render(), UNLABELLED);
    }

    #[test]
    fn labelled_blocks_parse_into_their_fields_and_text_stays_normative() {
        let spec = Spec::parse(LABELLED).unwrap();
        let requirement = &spec.requirements()[0];
        // The rule stays the normative part only: the SHALL check, the memory
        // indexer and the Memory tab never see the reasoning.
        assert_eq!(requirement.text, "The system SHALL store labels.");
        assert_eq!(
            requirement.why,
            "A missing label silently skews the kNN.\n\nLabels live on the dispatch path because a background sweep was rejected for its delay."
        );
        assert_eq!(
            requirement.decisions,
            [
                "Keep the label write on the dispatch path",
                "Name a DECISION memory record by title"
            ]
        );
        assert_eq!(
            requirement.history,
            [
                "- 2026-12-03 · added · plan d834ee41 \"Remove Laya from Mnemo\" · first cut · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)"
            ]
        );
        // A parsed spec keeps its bytes, labels included.
        assert_eq!(spec.render(), LABELLED);
    }

    #[test]
    fn canonical_render_places_reasoning_between_text_and_scenarios() {
        let mut requirement = Requirement::new(
            "Labels",
            "The system SHALL store labels.",
            vec![Scenario::new(
                "Store",
                vec!["a label is written".to_string()],
                vec!["it is stored".to_string()],
                vec![],
            )],
        );
        requirement.why = "A missing label silently skews the kNN.".to_string();
        requirement.decisions = vec!["Keep the label write on the dispatch path".to_string()];
        requirement.history = vec![
            "- 2026-12-03 · added · plan d834ee41 \"Remove Laya from Mnemo\" · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)".to_string(),
        ];
        let rendered = requirement.render();
        assert_eq!(
            rendered,
            "### Requirement: Labels\nThe system SHALL store labels.\n\n**Why:** A missing label silently skews the kNN.\n\n**Decisions:**\n- Keep the label write on the dispatch path\n\n**History:**\n- 2026-12-03 · added · plan d834ee41 \"Remove Laya from Mnemo\" · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)\n\n#### Scenario: Store\n- **WHEN** a label is written\n- **THEN** it is stored\n"
        );
        // Canonical output parses back into the same fields.
        let reparsed = Requirement::parse_block("Labels", &rendered);
        assert_eq!(reparsed.text, requirement.text);
        assert_eq!(reparsed.why, requirement.why);
        assert_eq!(reparsed.decisions, requirement.decisions);
        assert_eq!(reparsed.history, requirement.history);
        assert_eq!(reparsed.scenarios, requirement.scenarios);
    }

    #[test]
    fn parse_accepts_a_leading_byte_order_mark() {
        // PowerShell 5's `Set-Content -Encoding utf8` prefixes the file with
        // EF BB BF; the mark must not hide the `# <Capability>` heading.
        let text = format!("\u{feff}{REALISTIC}");
        let spec = Spec::parse(&text).expect("a leading BOM must not break the parse");
        assert_eq!(spec.capability(), "Dispatch routing");
        assert_eq!(spec.requirements().len(), 2);
        assert_eq!(spec.requirements()[1].name, "Explicit routing".to_string());
    }

    #[test]
    fn crlf_and_unknown_sections_round_trip() {
        let text = REALISTIC.replace('\n', "\r\n");
        assert_eq!(Spec::parse(&text).unwrap().render(), text);
    }

    #[test]
    fn duplicate_requirement_is_rejected() {
        let text = REALISTIC.replace(
            "### Requirement: Explicit routing",
            "### Requirement: Model changes are training labels",
        );
        assert_eq!(
            Spec::parse(&text),
            Err(SpecError::DuplicateRequirement {
                capability: "Dispatch routing".to_string(),
                requirement: "Model changes are training labels".to_string(),
            })
        );
    }

    #[test]
    fn required_structure_is_checked() {
        assert_eq!(
            Spec::parse("## Purpose\nx\n"),
            Err(SpecError::MissingCapability)
        );
        assert!(matches!(
            Spec::parse("# Cap\n\n## Requirements\n"),
            Err(SpecError::MissingPurpose { .. })
        ));
        assert!(matches!(
            Spec::parse("# Cap\n\n## Purpose\nx\n"),
            Err(SpecError::MissingRequirements { .. })
        ));
        let duplicate = "# Cap\n\n## Purpose\nx\n## Purpose\ny\n## Requirements\n";
        assert!(matches!(
            Spec::parse(duplicate),
            Err(SpecError::DuplicateSection { .. })
        ));
        let empty = "# Cap\n\n## Purpose\nx\n## Requirements\n### Requirement: \n";
        assert_eq!(
            Spec::parse(empty),
            Err(SpecError::EmptyRequirementName {
                capability: "Cap".to_string()
            })
        );
    }

    #[test]
    fn new_spec_and_requirement_render_in_openspec_format() {
        let mut spec = Spec::new("dispatch-routing");
        spec.purpose = "Current routing behavior.".to_string();
        spec.add_requirement(Requirement::new(
            "Labels",
            "The system MUST record labels.",
            vec![Scenario::new(
                "Change",
                vec!["a model changes".to_string()],
                vec!["a label is stored".to_string()],
                vec![],
            )],
        ));
        assert_eq!(
            spec.render(),
            "# dispatch-routing\n\n## Purpose\nCurrent routing behavior.\n\n## Requirements\n\n### Requirement: Labels\nThe system MUST record labels.\n\n#### Scenario: Change\n- **WHEN** a model changes\n- **THEN** a label is stored\n"
        );
        assert_eq!(Spec::parse(&spec.render()).unwrap().render(), spec.render());
    }

    #[test]
    fn scenario_renders_second_outcome_as_and() {
        let scenario = Scenario::new(
            "S",
            vec!["w".to_string()],
            vec!["t1".to_string(), "t2".to_string()],
            vec!["a".to_string()],
        );
        assert_eq!(
            scenario.render(),
            "#### Scenario: S\n- **WHEN** w\n- **THEN** t1\n- **AND** t2\n- **AND** a\n"
        );
    }

    #[test]
    fn spec_history_section_is_created_last_and_appended() {
        let mut spec = Spec::parse(REALISTIC).unwrap();
        assert!(spec.history().is_empty());
        spec.append_history(
            "- 2026-12-04 · plan abcd1234 \"A plan\" · added \"X\" · [change](../../changes/archive/x/)",
        );
        assert_eq!(
            spec.history(),
            ["- 2026-12-04 · plan abcd1234 \"A plan\" · added \"X\" · [change](../../changes/archive/x/)"]
        );
        let rendered = spec.render();
        assert!(rendered.ends_with(
            "## History\n\n- 2026-12-04 · plan abcd1234 \"A plan\" · added \"X\" · [change](../../changes/archive/x/)\n"
        ));
        assert!(
            rendered.find("## Compatibility notes").unwrap()
                < rendered.find(SPEC_HISTORY_SECTION).unwrap()
        );
    }

    #[test]
    fn spec_history_moves_after_removed_requirements() {
        let mut spec = Spec::parse(UNLABELLED).unwrap();
        spec.append_history("- first");
        spec.add_removed_requirement(
            "### Gone\nRemoved 2026-12-03 by plan abcd1234 \"Old\": replaced",
        );
        spec.append_history("- second");
        assert_eq!(spec.history(), ["- first", "- second"]);
        let rendered = spec.render();
        assert!(
            rendered.find("## Removed Requirements").unwrap()
                < rendered.find(SPEC_HISTORY_SECTION).unwrap()
        );
        assert!(rendered.ends_with("## History\n\n- first\n- second\n"));
    }

    #[test]
    fn replace_section_replaces_purpose_and_returns_old_body() {
        let mut spec = Spec::parse(UNLABELLED).unwrap();
        let old = spec
            .replace_section("Purpose", "Routing follows the plan's tier.\n")
            .unwrap();
        assert_eq!(
            old.as_deref(),
            Some("How Mnemo2 picks a worker's tier at dispatch.")
        );
        assert_eq!(spec.purpose(), "Routing follows the plan's tier.");
        assert_eq!(
            spec.section("Purpose").as_deref(),
            Some("Routing follows the plan's tier.")
        );
        assert!(spec
            .render()
            .contains("## Purpose\nRouting follows the plan's tier.\n\n## Requirements\n"));
    }

    #[test]
    fn replace_section_creates_missing_section_before_history() {
        let mut spec = Spec::parse(UNLABELLED).unwrap();
        spec.add_removed_requirement(
            "### Gone\nRemoved 2026-12-03 by plan abcd1234 \"Old\": replaced",
        );
        spec.append_history("- 2026-12-04 · plan abcd1234 \"A plan\" · added \"X\" · [change](x)");
        assert_eq!(
            spec.replace_section("Roster", "- den: three creatures\n")
                .unwrap(),
            None
        );
        assert_eq!(
            spec.section("Roster").as_deref(),
            Some("- den: three creatures")
        );
        let rendered = spec.render();
        let roster = rendered.find("## Roster").unwrap();
        assert!(roster < rendered.find("## Removed Requirements").unwrap());
        assert!(roster < rendered.find(SPEC_HISTORY_SECTION).unwrap());
        assert!(rendered.ends_with(
            "## History\n\n- 2026-12-04 · plan abcd1234 \"A plan\" · added \"X\" · [change](x)\n"
        ));
    }

    #[test]
    fn replace_section_refuses_requirements_and_history() {
        let mut spec = Spec::parse(UNLABELLED).unwrap();
        for title in ["Requirements", "History", "Removed Requirements", ""] {
            assert!(
                spec.replace_section(title, "no prose edit").is_err(),
                "{title}"
            );
        }
        assert_eq!(spec.render(), UNLABELLED);
        assert!(spec.section("Requirements").is_none());
    }

    /// A canonical spec whose spec-level History closes the document.
    const WITH_HISTORY: &str = "# Dispatch routing\n\n## Purpose\nRouting.\n\n## Requirements\n\n### Requirement: Labels\nThe system SHALL store labels.\n\n#### Scenario: Store\n- **WHEN** a label is written\n- **THEN** it is stored\n\n## History\n\n- 2026-12-04 · plan abcd1234 \"A plan\" · added \"Labels\" · [change](x)\n";

    #[test]
    fn spec_with_history_section_round_trips_byte_identical() {
        let spec = Spec::parse(WITH_HISTORY).unwrap();
        assert_eq!(
            spec.history(),
            ["- 2026-12-04 · plan abcd1234 \"A plan\" · added \"Labels\" · [change](x)"]
        );
        assert_eq!(spec.render(), WITH_HISTORY);
    }

    #[test]
    fn has_history_for_finds_requirement_and_spec_lines() {
        let labelled = Spec::parse(LABELLED).unwrap();
        assert!(labelled.has_history_for("d834ee41"));
        assert!(!labelled.has_history_for("ffffffff"));

        let mut spec = Spec::parse(UNLABELLED).unwrap();
        assert!(!spec.has_history_for("abcd1234"));
        spec.append_history("- 2026-12-04 · plan abcd1234 \"A plan\" · added \"X\" · [change](x)");
        assert!(spec.has_history_for("abcd1234"));

        let mut removed = Spec::parse(UNLABELLED).unwrap();
        removed.add_removed_requirement(
            "### Gone\nRemoved 2026-12-03 by plan abcd1234 \"Old\": replaced",
        );
        assert!(removed.has_history_for("abcd1234"));
    }
}

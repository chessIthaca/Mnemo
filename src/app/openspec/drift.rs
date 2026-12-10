// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Close-time drift pass over a capability's merged spec (plan 95b64c9b,
//! decision D6).
//!
//! A requirement delta never touches a spec's prose: the Purpose keeps saying
//! "Monsters are not built yet" for a year of merged monster work, a roster
//! table keeps disagreeing with the requirements, and an Open-question stays
//! listed after the plan answered it. FactoryGame's monsters spec drifted
//! exactly that way. This module finds such statements in the merged text
//! *before* the close writes anything, so the plan's author — who still has the
//! context — can fix or waive each one.
//!
//! - [`heuristic_items`] is the deterministic half: a stale-status check over
//!   the prose sections (Purpose and other `##` sections) that only runs when
//!   the plan actually changed the spec. It never blocks on a model.
//! - [`LlmDriftChecker`] is the cheap-model half, wired only when a client is
//!   configured. It is asked for the four kinds of drift and its findings must
//!   quote the merged text verbatim, so an invented one is dropped.
//! - [`model_view`] is what the model reads: the spec without the texts that
//!   record old states on purpose. [`changed_text`] sends only the blocks the
//!   plan changed instead of the whole earlier spec, and [`spec_parts`] splits
//!   a long spec at its section and requirement headings into parts that are
//!   checked at the same time, so a long spec is checked whole instead of
//!   running out of time half-checked. Every drift call is traced with the
//!   `SpecDrift` purpose and the plan id.
//! - [`run_drift`] is the entry point the close calls: heuristic findings
//!   first, then the model's (a model error is logged and ignored), deduplicated
//!   by kind and excerpt. Each model call is bounded by [`DRIFT_CALL_TIMEOUT`],
//!   so one slow spec cannot hold a close open.
//! - [`run_drift_with_timeout`] is the same pass with the limit supplied by the
//!   caller, and it reports whether the model pass completed — the close stores
//!   a spec's check hash only for a completed one, so a failed or timed-out
//!   check runs again on the next attempt.
//!
//! The heuristic never scans requirement blocks, the spec-level `## History`
//! and the `## Removed Requirements` ledger: those texts belong to the
//! requirement path, and History legitimately records old states. The model
//! view drops the same recorded old states — those sections, each requirement's
//! `**History:**` list and every `- Superseded during plan ` line — so neither
//! half of the pass can flag them.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::provider::trace::{LlmRequestContext, TracePurpose};
use crate::provider::{LlmClient, LlmEvent, Message};

/// The longest excerpt kept on a finding, in characters.
const EXCERPT_CAP: usize = 200;

/// The longest change list echoed into a heuristic explanation, in characters.
const CHANGES_CAP: usize = 200;

/// The most time one capability's model drift check may take.
///
/// A close runs the checks of its touched specs concurrently, so this is also
/// about the longest a close can wait on the model: past it the deterministic
/// findings stand and the close goes on. A timeout is not a spec verdict — the
/// spec is simply checked again on the next attempt.
pub const DRIFT_CALL_TIMEOUT: Duration = Duration::from_secs(90);

/// The most time one capability's drift check may take when a plan tool runs it
/// as an advisory preview.
///
/// The preview rides a `plan_create` or `plan_update` result, so it must not
/// hold the lead up long: a spec past this limit is named as not checked and
/// the close-time pass checks it again with [`DRIFT_CALL_TIMEOUT`].
pub const DRIFT_PREVIEW_TIMEOUT: Duration = Duration::from_secs(30);

/// The most spec characters one model call reads.
///
/// A longer spec is checked in parts of at most this many characters, one call
/// per part, all of them at the same time: the wall time stays near one part's
/// and no requirement block is ever split between two calls.
const DRIFT_PART_CHARS: usize = 12_000;

/// The most characters of changed text a drift prompt carries.
///
/// The prompt sends the blocks the plan changed, not the whole earlier spec;
/// a huge change list is cut with a trailing `[… cut]` line.
const CHANGED_TEXT_CAP: usize = 12_000;

/// Status phrases that a merged requirement may have just made false.
///
/// Matched case-insensitively; the list is deliberately literal, because each
/// entry is a phrase a real spec used to describe work that had not landed yet.
const STALE_PHRASES: &[&str] = &[
    "not built yet",
    "not yet built",
    "not built",
    "not yet implemented",
    "not implemented yet",
    "not implemented",
    "is planned",
    "are planned",
    "will be added",
    "coming soon",
    "todo",
    "tbd",
];

/// The sections whose text is owned by the requirement path, never scanned.
const SKIPPED_SECTIONS: &[&str] = &["History", "Removed Requirements"];

/// What kind of drift a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    /// A status sentence the new requirements made false.
    StaleStatement,
    /// Two requirements that cannot both hold.
    ConflictingRequirements,
    /// An Open-questions entry the plan answered.
    AnsweredQuestion,
    /// A roster or table row whose meaning the change altered.
    ChangedRow,
}

/// One drift finding: what is wrong, on which capability, quoting the text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftItem {
    /// What kind of drift this is.
    pub kind: DriftKind,
    /// The capability whose `spec.md` carries the finding.
    pub capability: String,
    /// The offending sentence or table row, verbatim from the merged spec.
    pub excerpt: String,
    /// One sentence saying why the plan's changes contradict the excerpt.
    pub explanation: String,
}

/// What the drift pass is told about the plan and the capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftInput {
    /// The capability whose spec was merged.
    pub capability: String,
    /// The spec text before the plan's deltas and edits.
    pub before: String,
    /// The merged spec text the close is about to write.
    pub after: String,
    /// The closing plan's id.
    pub plan_id: String,
    /// The closing plan's title.
    pub plan_title: String,
    /// Plain-words change lines, e.g. `added "Turret aggro"`.
    pub changes: Vec<String>,
}

/// A drift source the close can run over the merged spec.
#[async_trait]
pub trait SpecDriftChecker: Send + Sync {
    /// Find prose in `input.after` that the plan's changes contradict.
    async fn check(&self, input: &DriftInput) -> Result<Vec<DriftItem>, String>;
}

/// The cheap-model drift checker, wired to the host's `trivial` tier.
pub struct LlmDriftChecker {
    client: Arc<dyn LlmClient>,
}

impl LlmDriftChecker {
    /// Build a checker over one model client.
    pub fn new(client: Arc<dyn LlmClient>) -> Self {
        Self { client }
    }

    /// One part's model call: stream the reply into one text.
    ///
    /// The call carries `context`, so the trace record names the drift purpose
    /// and the plan whose spec is checked.
    async fn ask(
        &self,
        messages: &[Message],
        context: &LlmRequestContext,
    ) -> Result<String, String> {
        let stream = self
            .client
            .complete_with_context(messages, &[], None, context)
            .await
            .map_err(|error| format!("drift check model call failed: {error}"))?;
        use futures::StreamExt;
        let mut text = String::new();
        tokio::pin!(stream);
        while let Some(event) = stream.next().await {
            match event {
                LlmEvent::TextDelta { text: delta } => text.push_str(&delta),
                LlmEvent::Error { error } => {
                    return Err(format!("drift check model stream failed: {error}"))
                }
                _ => {}
            }
        }
        Ok(text)
    }
}

#[async_trait]
impl SpecDriftChecker for LlmDriftChecker {
    async fn check(&self, input: &DriftInput) -> Result<Vec<DriftItem>, String> {
        let before_view = model_view(&input.before);
        let after_view = model_view(&input.after);
        let changed = changed_text(&before_view, &after_view);
        let parts = spec_parts(&after_view);
        let total = parts.len();
        let context = spec_drift_context(&input.plan_id);
        let replies = futures::future::join_all(parts.iter().enumerate().map(|(index, part)| {
            let messages = vec![Message::user_text(prompt(
                input,
                &changed,
                part,
                index + 1,
                total,
            ))];
            let context = &context;
            async move { self.ask(&messages, context).await }
        }))
        .await;
        let mut items: Vec<DriftItem> = Vec::new();
        for reply in replies {
            // One failed part fails the whole spec's check: a half-checked spec
            // must be checked again, never reported as clean.
            let text = reply?;
            for item in parse_items(&text, input) {
                if items
                    .iter()
                    .any(|existing| existing.kind == item.kind && existing.excerpt == item.excerpt)
                {
                    continue;
                }
                items.push(item);
            }
        }
        Ok(items)
    }
}

/// The deterministic stale-status findings for a merged spec.
///
/// Silent when the plan listed no changes: a plan that did not touch the spec
/// cannot have made its prose stale, and a close with nothing to write has no
/// prose to check either. Each finding quotes one sentence or table row of
/// `input.after`, trimmed and capped at 200 characters, so the resolution step
/// can look for exactly that text.
pub fn heuristic_items(input: &DriftInput) -> Vec<DriftItem> {
    if input.changes.is_empty() {
        return Vec::new();
    }
    let changes = input.changes.join("; ");
    let changes = cap(&changes, CHANGES_CAP);
    let mut items: Vec<DriftItem> = Vec::new();
    for unit in prose_units(&input.after) {
        if !contains_stale_phrase(&unit) {
            continue;
        }
        let excerpt = cap(&unit, EXCERPT_CAP);
        if items.iter().any(|item| item.excerpt == excerpt) {
            continue;
        }
        items.push(DriftItem {
            kind: DriftKind::StaleStatement,
            capability: input.capability.clone(),
            excerpt,
            explanation: format!(
                "This status sentence may be stale now that the plan changed: {changes}"
            ),
        });
    }
    items
}

/// Run the heuristic pass and, when one is wired, the model pass.
///
/// Heuristic findings come first and a model finding with the same kind and
/// excerpt is dropped. A model error never blocks the close — it is reported on
/// stderr and the heuristic findings stand alone. The model call is bounded by
/// [`DRIFT_CALL_TIMEOUT`]; see [`run_drift_with_timeout`] for the caller-supplied
/// limit and the completion flag.
pub async fn run_drift(
    checker: Option<&dyn SpecDriftChecker>,
    input: &DriftInput,
) -> Vec<DriftItem> {
    run_drift_with_timeout(checker, input, DRIFT_CALL_TIMEOUT)
        .await
        .0
}

/// Run the heuristic pass and the model pass under a time limit.
///
/// Returns the findings and whether the model pass completed. Heuristic findings
/// come first and a model finding with the same kind and excerpt is dropped.
/// Without a checker nothing is left to wait for, so the pass counts as
/// completed. A model error or a timeout is reported on stderr, the heuristic
/// findings stand alone, and the pass reports `false` — a caller that remembers
/// what it checked must then check this capability again on its next attempt.
pub async fn run_drift_with_timeout(
    checker: Option<&dyn SpecDriftChecker>,
    input: &DriftInput,
    limit: Duration,
) -> (Vec<DriftItem>, bool) {
    let mut items = heuristic_items(input);
    let Some(checker) = checker else {
        return (items, true);
    };
    match tokio::time::timeout(limit, checker.check(input)).await {
        Ok(Ok(found)) => {
            for item in found {
                if items
                    .iter()
                    .any(|existing| existing.kind == item.kind && existing.excerpt == item.excerpt)
                {
                    continue;
                }
                items.push(item);
            }
            (items, true)
        }
        Ok(Err(error)) => {
            eprintln!(
                "spec drift check for capability '{}' skipped: {error}",
                input.capability
            );
            (items, false)
        }
        Err(_) => {
            eprintln!(
                "spec drift check for capability '{}' timed out after {} s; the deterministic \
                 check stands",
                input.capability,
                limit.as_secs()
            );
            (items, false)
        }
    }
}

/// The sentences and table rows of every prose section of a spec.
///
/// Requirement blocks (`### …` up to the next `###`/`##` heading), the
/// spec-level `## History` and `## Removed Requirements` are skipped. A heading
/// line itself is not prose. A line that starts with `|` is one table row; any
/// other line is split after `.!?` when whitespace or the line end follows, so
/// every unit stays a verbatim substring of the document.
fn prose_units(after: &str) -> Vec<String> {
    let mut units = Vec::new();
    let mut skip = false;
    for line in after.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("### ") {
            // A requirement block runs to the next level-three or level-two
            // heading, exactly as the spec parser delimits it.
            skip = true;
            continue;
        }
        if let Some(title) = trimmed.strip_prefix("## ") {
            let title = title.trim().trim_end_matches('#').trim();
            skip = SKIPPED_SECTIONS.contains(&title);
            continue;
        }
        if trimmed.starts_with('#') || skip || trimmed.is_empty() {
            continue;
        }
        for unit in sentences(trimmed) {
            if !units.contains(&unit) {
                units.push(unit);
            }
        }
    }
    units
}

/// Split one prose line into sentences, or keep a table row whole.
fn sentences(line: &str) -> Vec<String> {
    if line.starts_with('|') {
        return vec![line.to_string()];
    }
    let mut out = Vec::new();
    let mut start = 0;
    for (index, ch) in line.char_indices() {
        if !matches!(ch, '.' | '!' | '?') {
            continue;
        }
        let end = index + ch.len_utf8();
        let next_is_break = line[end..].chars().next().is_none_or(char::is_whitespace);
        if !next_is_break {
            continue;
        }
        let sentence = line[start..end].trim();
        if !sentence.is_empty() {
            out.push(sentence.to_string());
        }
        start = end;
    }
    let rest = line[start..].trim();
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
    out
}

/// Whether a prose unit carries one of the stale-status phrases.
fn contains_stale_phrase(unit: &str) -> bool {
    let lowered = unit.to_lowercase();
    STALE_PHRASES
        .iter()
        .any(|phrase| lowered.contains(phrase))
}

/// The spec as the drift model reads it: current text only.
///
/// Removes the texts that record old states on purpose — the spec-level
/// `## History` and `## Removed Requirements` sections, each requirement's
/// `**History:**` list and every `- Superseded during plan ` line — and keeps
/// every other line verbatim.
fn model_view(spec: &str) -> String {
    let lines: Vec<&str> = spec.lines().collect();
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim();
        if let Some(title) = trimmed.strip_prefix("## ") {
            let title = title.trim().trim_end_matches('#').trim();
            index += 1;
            if SKIPPED_SECTIONS.contains(&title) {
                // The section runs to the line before the next level-two heading.
                while index < lines.len() && !lines[index].trim().starts_with("## ") {
                    index += 1;
                }
                continue;
            }
            kept.push(line);
            continue;
        }
        if trimmed.starts_with("**History:**") {
            // The list lines and blank lines that follow it belong to it too.
            index += 1;
            while index < lines.len() {
                let follow = lines[index].trim();
                if follow.is_empty() || follow.starts_with("- ") {
                    index += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        if trimmed.starts_with("- Superseded during plan ") {
            index += 1;
            continue;
        }
        kept.push(line);
        index += 1;
    }
    kept.join("\n")
}

/// The view's blocks: one per `##` section or `###` requirement heading.
///
/// The text before the first heading is a block of its own, and a `####`
/// scenario line stays inside its requirement's block, so a part never splits
/// a requirement.
fn spec_blocks(view: &str) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in view.lines() {
        let starts_block = line.starts_with("## ") || line.starts_with("### ");
        if starts_block && !current.is_empty() {
            blocks.push(current.join("\n"));
            current.clear();
        }
        current.push(line);
    }
    if !current.is_empty() {
        blocks.push(current.join("\n"));
    }
    blocks
}

/// The text the plan changed, for the prompt: the blocks that differ.
///
/// The after-blocks the earlier spec did not hold are listed under
/// `CHANGED OR ADDED:`, the before-blocks the merged spec dropped under
/// `REMOVED OR REPLACED:`. The result is capped at [`CHANGED_TEXT_CAP`]
/// characters with a trailing `[… cut]` line.
fn changed_text(before_view: &str, after_view: &str) -> String {
    let before = trimmed_blocks(before_view);
    let after = trimmed_blocks(after_view);
    let added = new_blocks(&after, &before);
    let removed = new_blocks(&before, &after);
    let mut text = String::new();
    if !added.is_empty() {
        text.push_str("CHANGED OR ADDED:\n");
        text.push_str(&added.join("\n\n"));
    }
    if !removed.is_empty() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str("REMOVED OR REPLACED:\n");
        text.push_str(&removed.join("\n\n"));
    }
    if text.is_empty() {
        return "(no text changed)".to_string();
    }
    if text.chars().count() > CHANGED_TEXT_CAP {
        let cut: String = text.chars().take(CHANGED_TEXT_CAP).collect();
        return format!("{cut}\n[… cut]");
    }
    text
}

/// The view's blocks, trimmed, for comparing two views.
fn trimmed_blocks(view: &str) -> Vec<String> {
    spec_blocks(view)
        .iter()
        .map(|block| block.trim().to_string())
        .filter(|block| !block.is_empty())
        .collect()
}

/// The blocks of `source` that `other` does not hold, in order and without
/// repeats.
fn new_blocks(source: &[String], other: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for block in source {
        if other.contains(block) || out.contains(block) {
            continue;
        }
        out.push(block.clone());
    }
    out
}

/// The view split into parts of at most [`DRIFT_PART_CHARS`] characters.
///
/// Blocks are packed greedily in order, so a part never splits a requirement;
/// a block larger than the limit is a part of its own. A view within the limit
/// is exactly one part, and an empty view is one empty part — never no part.
fn spec_parts(after_view: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    for block in spec_blocks(after_view) {
        let length = block.chars().count();
        match current.take() {
            None => {
                if length > DRIFT_PART_CHARS {
                    parts.push(block);
                } else {
                    current = Some(block);
                }
            }
            Some(mut packed) => {
                if packed.chars().count() + 1 + length <= DRIFT_PART_CHARS {
                    packed.push('\n');
                    packed.push_str(&block);
                    current = Some(packed);
                } else {
                    parts.push(packed);
                    if length > DRIFT_PART_CHARS {
                        parts.push(block);
                    } else {
                        current = Some(block);
                    }
                }
            }
        }
    }
    if let Some(packed) = current {
        parts.push(packed);
    }
    if parts.is_empty() {
        parts.push(String::new());
    }
    parts
}

/// The trace context of a drift model call: the system actor, the drift purpose
/// and the plan whose spec is checked.
fn spec_drift_context(plan_id: &str) -> LlmRequestContext {
    let mut context = LlmRequestContext::system(TracePurpose::SpecDrift);
    if let Some(attribution) = context.attribution.as_mut() {
        attribution.plan_id = Some(plan_id.to_string());
    }
    context
}

/// The model prompt for one spec part: the plan's changes, the text it changed,
/// the four kinds, and the part to read.
///
/// The earlier spec is sent as the blocks the plan changed, never whole, and
/// the merged spec as one part, so a long spec is checked in pieces that run at
/// the same time.
fn prompt(input: &DriftInput, changed: &str, part: &str, index: usize, total: usize) -> String {
    let changes = if input.changes.is_empty() {
        "(none listed)".to_string()
    } else {
        input
            .changes
            .iter()
            .map(|change| format!("- {change}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "Plan {plan_id} \"{title}\" changed the OpenSpec capability '{capability}'.\n\n\
         The requirement changes it made:\n{changes}\n\n\
         The text the plan changed:\n{changed}\n\n\
         Find prose in SPEC PART {index} of {total} that those changes now contradict. Report \
         exactly these kinds:\n\
         - stale_statement: a purpose or status sentence the merged requirements make wrong\n\
         - conflicting_requirements: two requirements that cannot both hold\n\
         - answered_question: an open question the plan now answers\n\
         - changed_row: a roster or table row whose meaning the change altered\n\n\
         Report only contradictions inside SPEC PART {index} of {total}, with the excerpt copied \
         verbatim from this part: one sentence or table row. Return ONLY a JSON array of objects \
         with the fields kind (one of stale_statement, conflicting_requirements, \
         answered_question, changed_row), excerpt (copied verbatim from this part: one sentence \
         or table row) and explanation (one sentence). Return [] when nothing is contradicted. \
         No prose, no code fence.\n\n\
         SPEC PART {index} of {total}:\n{part}",
        plan_id = input.plan_id,
        title = input.plan_title,
        capability = input.capability,
    )
}

/// A model finding before its kind and excerpt are validated.
#[derive(Debug, Deserialize)]
struct RawDriftItem {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    excerpt: String,
    #[serde(default)]
    explanation: String,
}

/// Parse the model's reply: the JSON array between the first `[` and last `]`.
///
/// Items with an unknown kind, an empty excerpt or an excerpt that is not a
/// verbatim substring of the merged spec are dropped — a model that paraphrases
/// or invents text cannot create a finding the lead would then have to resolve.
fn parse_items(text: &str, input: &DriftInput) -> Vec<DriftItem> {
    let Some(start) = text.find('[') else {
        return Vec::new();
    };
    let Some(end) = text.rfind(']') else {
        return Vec::new();
    };
    if end <= start {
        return Vec::new();
    }
    let Ok(raw) = serde_json::from_str::<Vec<RawDriftItem>>(&text[start..=end]) else {
        return Vec::new();
    };
    let mut items: Vec<DriftItem> = Vec::new();
    for raw in raw {
        let Some(kind) = drift_kind(&raw.kind) else {
            continue;
        };
        let excerpt = raw.excerpt.trim();
        if excerpt.is_empty() || !input.after.contains(excerpt) {
            continue;
        }
        let excerpt = cap(excerpt, EXCERPT_CAP);
        if items
            .iter()
            .any(|existing| existing.kind == kind && existing.excerpt == excerpt)
        {
            continue;
        }
        let explanation = raw.explanation.trim();
        let explanation = if explanation.is_empty() {
            "The plan's requirement changes may contradict this text.".to_string()
        } else {
            explanation.to_string()
        };
        items.push(DriftItem {
            kind,
            capability: input.capability.clone(),
            excerpt,
            explanation,
        });
    }
    items
}

/// The drift kind a model reply names, if it is one of the four.
fn drift_kind(kind: &str) -> Option<DriftKind> {
    match kind.trim() {
        "stale_statement" => Some(DriftKind::StaleStatement),
        "conflicting_requirements" => Some(DriftKind::ConflictingRequirements),
        "answered_question" => Some(DriftKind::AnsweredQuestion),
        "changed_row" => Some(DriftKind::ChangedRow),
        _ => None,
    }
}

/// The text cut at `limit` characters.
fn cap(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use futures::stream::BoxStream;

    use crate::error::Result;
    use crate::provider::trace::TraceActorKind;
    use crate::provider::{Capabilities, FinishReason, ProviderKind, ToolChoice, ToolSchema};

    /// A spec whose Purpose carries a stale status sentence.
    const MONSTERS: &str = "# monsters\n\n\
## Purpose\n\n\
The world's creatures. Monsters are not built yet.\n\n\
## Requirements\n\n\
### Requirement: Den spawning\n\n\
Dens SHALL spawn one monster per night.\n\n\
#### Scenario: A den spawns\n\n\
- **WHEN** night falls\n- **THEN** one monster appears\n\n\
## Open questions\n\n\
- Should monsters hunt in packs?\n";

    /// A spec whose requirement text, History and removed ledger all say
    /// "not implemented" while its prose says nothing stale.
    const NOISY_REQUIREMENTS: &str = "# monsters\n\n\
## Purpose\n\n\
Monsters live in the world.\n\n\
## Requirements\n\n\
### Requirement: Den spawning\n\n\
Dens SHALL spawn one monster per night. This is not implemented yet.\n\n\
**Why:** The old approach was not built.\n\n\
**History:**\n\
- 2026-01-01 · added · plan abcd1234 \"Den spawning\"\n\n\
## Removed Requirements\n\n\
### Old den\n\
Removed 2026-01-01: todo · [change](x)\n\n\
## History\n\n\
- 2026-01-01 · added · plan abcd1234 \"Den spawning\" · [change](x)\n";

    /// A model client that replies with a fixed text, or fails when `reply`
    /// is `None`, and records every prompts it was sent.
    struct FakeLlm {
        reply: Option<String>,
        caps: Capabilities,
        prompts: std::sync::Mutex<Vec<String>>,
    }

    impl FakeLlm {
        fn replying(text: &str) -> Arc<Self> {
            Arc::new(Self {
                reply: Some(text.to_string()),
                caps: Capabilities::openai(),
                prompts: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn failing() -> Arc<Self> {
            Arc::new(Self {
                reply: None,
                caps: Capabilities::openai(),
                prompts: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn prompts(&self) -> Vec<String> {
            self.prompts.lock().expect("prompt lock").clone()
        }
    }

    #[async_trait]
    impl LlmClient for FakeLlm {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }

        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }

        fn model(&self) -> &str {
            "fake-drift"
        }

        async fn complete(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<ToolChoice>,
        ) -> Result<BoxStream<'_, LlmEvent>> {
            if let Some(first) = messages.first() {
                self.prompts
                    .lock()
                    .expect("prompt lock")
                    .push(first.content.as_text());
            }
            let Some(text) = &self.reply else {
                return Err(crate::error::Error::Memory("model down".to_string()));
            };
            let events = vec![
                LlmEvent::TextDelta { text: text.clone() },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ];
            Ok(Box::pin(futures::stream::iter(events)))
        }
    }

    fn input(after: &str, changes: &[&str]) -> DriftInput {
        DriftInput {
            capability: "monsters".to_string(),
            before: "# monsters\n\n## Purpose\n\nMonsters are not built yet.\n".to_string(),
            after: after.to_string(),
            plan_id: "abcd1234".to_string(),
            plan_title: "Monster aggro".to_string(),
            changes: changes.iter().map(|change| change.to_string()).collect(),
        }
    }

    #[test]
    fn heuristic_flags_not_built_yet_in_purpose() {
        let input = input(MONSTERS, &["added \"Turret aggro\""]);
        let items = heuristic_items(&input);
        assert_eq!(items.len(), 1, "one stale sentence: {items:?}");
        assert_eq!(items[0].kind, DriftKind::StaleStatement);
        assert_eq!(items[0].capability, "monsters");
        assert_eq!(items[0].excerpt, "Monsters are not built yet.");
        assert!(
            items[0].explanation.contains("added \"Turret aggro\""),
            "the explanation names the change: {}",
            items[0].explanation
        );
    }

    #[test]
    fn heuristic_ignores_requirement_text_and_history() {
        let input = input(NOISY_REQUIREMENTS, &["added \"Turret aggro\""]);
        assert!(
            heuristic_items(&input).is_empty(),
            "requirement text, History and removed entries are not prose"
        );
    }

    #[test]
    fn heuristic_is_silent_without_changes() {
        assert!(heuristic_items(&input(MONSTERS, &[])).is_empty());
    }

    #[tokio::test]
    async fn llm_items_are_parsed_and_unknown_or_invented_excerpts_dropped() {
        let llm = FakeLlm::replying(
            "Here you go:\n\
[\n\
  {\"kind\":\"stale_statement\",\"excerpt\":\"Monsters are not built yet.\",\"explanation\":\"The new aggro requirement contradicts this status line.\"},\n\
  {\"kind\":\"made_up_kind\",\"excerpt\":\"Monsters are not built yet.\",\"explanation\":\"unknown kind\"},\n\
  {\"kind\":\"answered_question\",\"excerpt\":\"Should monsters hunt in packs?\",\"explanation\":\"The plan answered it.\"},\n\
  {\"kind\":\"changed_row\",\"excerpt\":\"A row that the model invented.\",\"explanation\":\"not verbatim\"}\n\
]\nDone.",
        );
        let input = input(MONSTERS, &["added \"Turret aggro\""]);
        let items = LlmDriftChecker::new(llm.clone())
            .check(&input)
            .await
            .expect("the fake replies");
        assert_eq!(
            items,
            vec![
                DriftItem {
                    kind: DriftKind::StaleStatement,
                    capability: "monsters".to_string(),
                    excerpt: "Monsters are not built yet.".to_string(),
                    explanation: "The new aggro requirement contradicts this status line."
                        .to_string(),
                },
                DriftItem {
                    kind: DriftKind::AnsweredQuestion,
                    capability: "monsters".to_string(),
                    excerpt: "Should monsters hunt in packs?".to_string(),
                    explanation: "The plan answered it.".to_string(),
                },
            ]
        );
        let prompts = llm.prompts();
        assert_eq!(prompts.len(), 1, "one part, one user message");
        assert!(
            prompts[0].contains("SPEC PART 1 of 1"),
            "the prompt carries the part it checks"
        );
        assert!(prompts[0].contains("Monsters are not built yet."));
    }

    #[tokio::test]
    async fn llm_error_falls_back_to_heuristic() {
        let input = input(MONSTERS, &["added \"Turret aggro\""]);
        let checker = LlmDriftChecker::new(FakeLlm::failing());
        let items = run_drift(Some(&checker), &input).await;
        assert_eq!(items, heuristic_items(&input));
        assert_eq!(items.len(), 1, "the heuristic still runs");
    }

    /// A checker that never answers quickly: the model is still thinking.
    struct SlowDrift;

    #[async_trait]
    impl SpecDriftChecker for SlowDrift {
        async fn check(&self, _input: &DriftInput) -> std::result::Result<Vec<DriftItem>, String> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn a_slow_checker_times_out_and_the_heuristic_stands() {
        let input = input(MONSTERS, &["added \"Turret aggro\""]);
        let checker = SlowDrift;
        let (items, completed) =
            run_drift_with_timeout(Some(&checker), &input, Duration::from_millis(50)).await;
        assert!(!completed, "a timed-out model pass is not a completed one");
        assert_eq!(items, heuristic_items(&input));
        assert_eq!(items.len(), 1, "the deterministic check still runs");
    }

    #[tokio::test]
    async fn run_drift_dedupes() {
        let llm = FakeLlm::replying(
            "[\n\
  {\"kind\":\"stale_statement\",\"excerpt\":\"Monsters are not built yet.\",\"explanation\":\"same finding\"},\n\
  {\"kind\":\"answered_question\",\"excerpt\":\"Should monsters hunt in packs?\",\"explanation\":\"The plan answered it, so drop it from Open questions.\"}\n\
]",
        );
        let input = input(MONSTERS, &["added \"Turret aggro\""]);
        let checker = LlmDriftChecker::new(llm);
        let items = run_drift(Some(&checker), &input).await;
        assert_eq!(items.len(), 2, "the duplicate is dropped: {items:?}");
        assert_eq!(items[0].kind, DriftKind::StaleStatement);
        assert_eq!(items[1].kind, DriftKind::AnsweredQuestion);
        assert_eq!(
            items
                .iter()
                .filter(|item| item.excerpt == "Monsters are not built yet.")
                .count(),
            1
        );
    }

    /// A model answer derived from the prompt it was sent, or `None` to fail
    /// that call.
    type Script = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

    /// A model client whose answer is a function of the prompt it was sent, and
    /// which records the trace context of every call.
    struct ScriptedLlm {
        script: Script,
        caps: Capabilities,
        prompts: std::sync::Mutex<Vec<String>>,
        contexts: std::sync::Mutex<Vec<LlmRequestContext>>,
    }

    impl ScriptedLlm {
        fn new(script: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                script: Box::new(script),
                caps: Capabilities::openai(),
                prompts: std::sync::Mutex::new(Vec::new()),
                contexts: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn prompts(&self) -> Vec<String> {
            self.prompts.lock().expect("prompt lock").clone()
        }

        fn contexts(&self) -> Vec<LlmRequestContext> {
            self.contexts.lock().expect("context lock").clone()
        }
    }

    #[async_trait]
    impl LlmClient for ScriptedLlm {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }

        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }

        fn model(&self) -> &str {
            "scripted-drift"
        }

        async fn complete(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<ToolChoice>,
        ) -> Result<BoxStream<'_, LlmEvent>> {
            let prompt = messages
                .first()
                .map(|message| message.content.as_text())
                .unwrap_or_default();
            self.prompts
                .lock()
                .expect("prompt lock")
                .push(prompt.clone());
            let Some(text) = (self.script)(&prompt) else {
                return Err(crate::error::Error::Memory("model down".to_string()));
            };
            let events = vec![
                LlmEvent::TextDelta { text },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ];
            Ok(Box::pin(futures::stream::iter(events)))
        }

        async fn complete_with_context(
            &self,
            messages: &[Message],
            tools: &[ToolSchema],
            tool_choice: Option<ToolChoice>,
            context: &LlmRequestContext,
        ) -> Result<BoxStream<'_, LlmEvent>> {
            self.contexts
                .lock()
                .expect("context lock")
                .push(context.clone());
            self.complete(messages, tools, tool_choice).await
        }
    }

    /// The specification part a drift prompt carries.
    fn part_of(prompt: &str) -> &str {
        let start = prompt.rfind("SPEC PART ").expect("a part section");
        let rest = &prompt[start..];
        match rest.find(":\n") {
            Some(index) => &rest[index + 2..],
            None => rest,
        }
    }

    /// One requirement block of at least `chars` characters.
    fn block(heading: &str, sentence: &str, chars: usize) -> String {
        let mut text = format!("### Requirement: {heading}\n\n{sentence} ");
        while text.chars().count() < chars {
            text.push_str("Filler prose that pads the requirement block. ");
        }
        text.push('\n');
        text
    }

    /// A spec of `count` requirement blocks, each one about 800 characters.
    fn long_spec(count: usize) -> String {
        let mut spec = String::from("# big\n\n");
        for index in 0..count {
            spec.push_str(&block(
                &format!("Filler {index}"),
                &format!("Requirement {index} SHALL hold."),
                800,
            ));
            spec.push('\n');
        }
        spec
    }

    #[test]
    fn model_view_drops_history_and_superseded_lines() {
        let spec = [
            "# monsters",
            "",
            "## Purpose",
            "",
            "Monsters live in the world.",
            "",
            "## Requirements",
            "",
            "### Requirement: Den spawning",
            "",
            "Dens SHALL spawn one monster per night.",
            "",
            "**Decisions:**",
            "- The spawn happens at dusk.",
            "- Superseded during plan abcd1234: \"Dens SHALL spawn two monsters.\" — rejected because the plan changed the number.",
            "",
            "**History:**",
            "- 2026-01-01 · added · plan abcd1234 \"Den spawning\"",
            "",
            "#### Scenario: A den spawns",
            "",
            "- **WHEN** night falls",
            "- **THEN** one monster appears",
            "",
            "## Removed Requirements",
            "",
            "### Old den",
            "",
            "Removed 2026-01-01: todo",
            "",
            "## History",
            "",
            "- 2026-01-01 · added · plan abcd1234 \"Den spawning\"",
        ]
        .join("\n");
        let view = model_view(&spec);
        for kept in [
            "## Purpose",
            "Monsters live in the world.",
            "### Requirement: Den spawning",
            "Dens SHALL spawn one monster per night.",
            "- The spawn happens at dusk.",
            "#### Scenario: A den spawns",
            "- **THEN** one monster appears",
        ] {
            assert!(view.contains(kept), "the view keeps {kept}:\n{view}");
        }
        for dropped in [
            "## History",
            "## Removed Requirements",
            "**History:**",
            "Superseded during plan",
            "### Old den",
            "Removed 2026-01-01",
            "2026-01-01 · added",
            "Dens SHALL spawn two monsters.",
        ] {
            assert!(!view.contains(dropped), "the view drops {dropped}:\n{view}");
        }
    }

    #[tokio::test]
    async fn a_short_spec_is_checked_in_one_call() {
        let llm = FakeLlm::replying("[]");
        let input = input(MONSTERS, &["added \"Turret aggro\""]);
        let items = LlmDriftChecker::new(llm.clone())
            .check(&input)
            .await
            .expect("the fake replies");
        assert!(items.is_empty());
        let prompts = llm.prompts();
        assert_eq!(prompts.len(), 1, "a short spec is one call");
        assert!(prompts[0].contains("SPEC PART 1 of 1"));
        assert!(
            !prompts[0].contains("BEFORE:"),
            "the whole earlier spec is not sent any more"
        );
    }

    #[tokio::test]
    async fn a_long_spec_is_checked_in_parts_and_every_part_is_asked() {
        let after = long_spec(40);
        assert!(
            after.chars().count() > 2 * DRIFT_PART_CHARS,
            "the fixture is longer than two parts: {}",
            after.chars().count()
        );
        let llm = ScriptedLlm::new(|prompt: &str| {
            let part = part_of(prompt);
            let heading = part
                .lines()
                .find_map(|line| line.strip_prefix("### Requirement: "))?;
            let index = heading.trim().strip_prefix("Filler ")?;
            Some(format!(
                "[{{\"kind\":\"stale_statement\",\"excerpt\":\"Requirement {index} SHALL hold.\",\"explanation\":\"echoed from this part\"}}]"
            ))
        });
        let input = input(&after, &["added \"Filler 0\""]);
        let items = LlmDriftChecker::new(llm.clone())
            .check(&input)
            .await
            .expect("every part replies");
        let prompts = llm.prompts();
        assert!(
            prompts.len() >= 3,
            "a long spec is checked in parts: {}",
            prompts.len()
        );
        assert_eq!(items.len(), prompts.len(), "one finding per part, merged");
        for index in 0..40 {
            let heading = format!("### Requirement: Filler {index}");
            let holders = prompts
                .iter()
                .filter(|prompt| part_of(prompt).lines().any(|line| line.trim() == heading))
                .count();
            assert_eq!(holders, 1, "{heading} is in exactly one part");
        }
    }

    #[tokio::test]
    async fn the_prompt_carries_the_changed_text_not_the_whole_before() {
        let before = [
            "# monsters",
            "",
            "## Requirements",
            "",
            "### Requirement: Unchanged one",
            "",
            "Unchanged rules SHALL hold. Unique unchanged sentence here.",
            "",
            "### Requirement: Removed one",
            "",
            "RemovedBlock SHALL be deleted by this plan.",
            "",
            "### Requirement: Modified one",
            "",
            "The old modified sentence is replaced.",
        ]
        .join("\n");
        let after = [
            "# monsters",
            "",
            "## Requirements",
            "",
            "### Requirement: Unchanged one",
            "",
            "Unchanged rules SHALL hold. Unique unchanged sentence here.",
            "",
            "### Requirement: Modified one",
            "",
            "The new modified sentence appeared.",
        ]
        .join("\n");
        let llm = FakeLlm::replying("[]");
        let mut input = input(&after, &["modified \"Modified one\""]);
        input.before = before;
        let items = LlmDriftChecker::new(llm.clone())
            .check(&input)
            .await
            .expect("the fake replies");
        assert!(items.is_empty());
        let prompts = llm.prompts();
        assert_eq!(prompts.len(), 1, "one part, one call");
        let prompt = &prompts[0];
        let changed_at = prompt
            .find("The text the plan changed:")
            .expect("the changed-text section");
        let part_at = prompt.find("SPEC PART 1 of 1:").expect("the part section");
        let changed = &prompt[changed_at..part_at];
        let (added_text, removed_text) = changed
            .split_once("REMOVED OR REPLACED:")
            .expect("the removed section");
        assert!(
            added_text.contains("CHANGED OR ADDED:"),
            "the new block is listed as changed: {changed}"
        );
        assert!(added_text.contains("The new modified sentence appeared."));
        assert!(
            !added_text.contains("The old modified sentence is replaced."),
            "the earlier version of a changed block is not listed as changed: {added_text}"
        );
        assert!(
            removed_text.contains("RemovedBlock SHALL be deleted by this plan."),
            "the dropped block is listed as removed: {removed_text}"
        );
        assert_eq!(
            prompt.matches("Unique unchanged sentence here.").count(),
            1,
            "the unchanged block appears once, in the part"
        );
        assert!(part_of(prompt).contains("Unique unchanged sentence here."));
    }

    #[tokio::test]
    async fn a_failing_part_fails_the_check() {
        let mut after = String::from("# big\n\n");
        after.push_str(&block("First part", "FirstPart SHALL hold.", 8_000));
        after.push('\n');
        after.push_str(&block(
            "Marker part",
            "The marker sentence SHALL hold.",
            8_000,
        ));
        after.push('\n');
        let llm = ScriptedLlm::new(|prompt: &str| {
            if part_of(prompt).contains("The marker sentence SHALL hold.") {
                return None;
            }
            Some("[]".to_string())
        });
        let input = input(&after, &["added \"Marker part\""]);
        let error = LlmDriftChecker::new(llm.clone())
            .check(&input)
            .await
            .expect_err("one failed part fails the spec's check");
        assert!(error.contains("drift check model call failed"), "{error}");
        assert_eq!(llm.prompts().len(), 2, "both parts were asked");
    }

    #[tokio::test]
    async fn drift_calls_carry_the_spec_drift_purpose_and_plan() {
        let llm = ScriptedLlm::new(|_prompt: &str| Some("[]".to_string()));
        let input = input(MONSTERS, &["added \"Turret aggro\""]);
        LlmDriftChecker::new(llm.clone())
            .check(&input)
            .await
            .expect("the fake replies");
        let contexts = llm.contexts();
        assert_eq!(contexts.len(), 1, "one part, one traced call");
        let attribution = contexts[0].attribution.clone().expect("an attributed call");
        assert_eq!(attribution.purpose, TracePurpose::SpecDrift);
        assert_eq!(attribution.actor_kind, TraceActorKind::System);
        assert_eq!(attribution.plan_id.as_deref(), Some("abcd1234"));
    }
}

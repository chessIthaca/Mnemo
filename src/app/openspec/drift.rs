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
//! - [`run_drift`] is the entry point the close calls: heuristic findings
//!   first, then the model's (a model error is logged and ignored), deduplicated
//!   by kind and excerpt. Each model call is bounded by [`DRIFT_CALL_TIMEOUT`],
//!   so one slow spec cannot hold a close open.
//! - [`run_drift_with_timeout`] is the same pass with the limit supplied by the
//!   caller, and it reports whether the model pass completed — the close stores
//!   a spec's check hash only for a completed one, so a failed or timed-out
//!   check runs again on the next attempt.
//!
//! Requirement blocks, the spec-level `## History` and the
//! `## Removed Requirements` ledger are never scanned: those texts belong to
//! the requirement path, and History legitimately records old states.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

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
}

#[async_trait]
impl SpecDriftChecker for LlmDriftChecker {
    async fn check(&self, input: &DriftInput) -> Result<Vec<DriftItem>, String> {
        let messages = vec![Message::user_text(prompt(input))];
        let stream = self
            .client
            .complete(&messages, &[], None)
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
        Ok(parse_items(&text, input))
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

/// The model prompt: the plan's changes, the four kinds, and both spec texts.
fn prompt(input: &DriftInput) -> String {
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
         Find prose in the AFTER spec that those changes now contradict. Report exactly these \
         kinds:\n\
         - stale_statement: a purpose or status sentence the merged requirements make wrong\n\
         - conflicting_requirements: two requirements that cannot both hold\n\
         - answered_question: an open question the plan now answers\n\
         - changed_row: a roster or table row whose meaning the change altered\n\n\
         Return ONLY a JSON array of objects with the fields kind (one of stale_statement, \
         conflicting_requirements, answered_question, changed_row), excerpt (copied verbatim \
         from the AFTER text: one sentence or table row) and explanation (one sentence). \
         Return [] when nothing is contradicted. No prose, no code fence.\n\n\
         BEFORE:\n{before}\n\nAFTER:\n{after}",
        plan_id = input.plan_id,
        title = input.plan_title,
        capability = input.capability,
        before = input.before,
        after = input.after,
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
        assert_eq!(prompts.len(), 1, "one user message");
        assert!(prompts[0].contains("AFTER:"), "the prompt carries the after text");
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
}

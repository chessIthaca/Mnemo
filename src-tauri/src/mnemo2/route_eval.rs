// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The routing eval's core (plan 2ba2168a, design §4.8; four labels since
//! design §5.1) — the corpora, the sequential classification pass, the
//! threshold table that suggests `min_confidence_4` / `min_confidence_3` /
//! `min_confidence_2`, and the `route_eval.json` record the Laya page reads
//! back.
//!
//! Two surfaces share it: the `mnemo2-app` package's
//! `mnemo2_route_eval` example (`src-tauri/mnemo2-app/examples/mnemo2_route_eval.rs`,
//! `--laya-url` required) and the automatic Laya check (`super::laya_check`,
//! which runs [`run_check`] against the lead engine's attached classifier).
//! Corpus parsing and the table math are pure; the classification runs take a
//! [`Classifier`], and the tests drive them with stubs, so no test touches the
//! network.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use mnemo::training_log_dir;
use mnemo::RouteKnn;
use mnemo::{route_question, text_sha256, OfferedLabels};
use mnemo::config::endpoints::{TierLadder, TIER_IDS};
use mnemo::memory::classifier::{Answer, Classifier};

use super::dispatch_routing::{DispatchRoutingRow, RoutingSettings};

/// The hand-set corpus shipped with the repo (`tests/fixtures/route_eval.jsonl`),
/// embedded so the automatic Laya check needs no fixture path at runtime.
pub const HAND_SET_JSONL: &str = include_str!("../../tests/fixtures/route_eval.jsonl");

/// The four labels, easiest first — the eval's expected labels (`involved`
/// is `medium`, `hard` is `high`; design §5.1).
pub const TIERS: [&str; 4] = ["trivial", "routine", "involved", "hard"];

/// The lowest gate the sweep tries.
const GATE_START: f64 = 0.25;
/// The distance between two swept gates.
const GATE_STEP: f64 = 0.025;
/// How many gates the sweep tries (`0.25..=0.80` inclusive).
const GATE_COUNT: usize = 23;
/// The accuracy floor on routed prompts a suggested gate must keep.
const TARGET_ACCURACY: f64 = 0.90;

/// One eval case: the text Laya is asked about and the tier a correct answer
/// names.
#[derive(Clone, Debug, PartialEq)]
pub struct EvalCase {
    /// The step-spec / first-prompt text handed to Laya.
    pub text: String,
    /// The tier a correct answer names; `None` means the case must not clear
    /// the gate (a vague text a calibrated gate has to reject).
    pub expected: Option<String>,
}

/// The gates the sweep tries: `0.25..=0.80` in `0.025` steps, 23 rows.
pub fn sweep_gates() -> Vec<f64> {
    (0..GATE_COUNT)
        .map(|index| GATE_START + index as f64 * GATE_STEP)
        .collect()
}

/// One row of the hand-set fixture.
#[derive(Debug, Deserialize)]
struct HandRow {
    /// The step-spec text.
    text: String,
    /// The tier a correct answer names; absent or `null` = must not route.
    #[serde(default)]
    expected: Option<String>,
}

/// Parse the hand-set JSONL: one object per line with `text` and an optional
/// `expected` tier. Blank lines and `#` comments are skipped; any other
/// problem is an error naming the line.
pub fn parse_hand_set(jsonl: &str) -> Result<Vec<EvalCase>, String> {
    let mut cases = Vec::new();
    for (index, line) in jsonl.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let row: HandRow =
            serde_json::from_str(line).map_err(|error| format!("line {}: {error}", index + 1))?;
        let expected = match row.expected.as_deref() {
            None => None,
            Some(label) if TIERS.contains(&label) => Some(label.to_string()),
            Some(other) => {
                return Err(format!("line {}: unknown tier '{other}'", index + 1));
            }
        };
        let text = row.text.trim();
        if text.is_empty() {
            return Err(format!("line {}: empty text", index + 1));
        }
        cases.push(EvalCase { text: text.to_string(), expected });
    }
    if cases.is_empty() {
        return Err("the hand set is empty".to_string());
    }
    Ok(cases)
}

/// Strip the markdown emphasis a plan/review line carries (`**` and
/// backticks) and collapse whitespace — the text Laya reads should be the
/// prose, not the formatting. A single `*` survives because plan steps carry
/// globs (`src/headless/*`).
fn strip_markdown(text: &str) -> String {
    let cleaned = text.replace("**", "").replace('`', "");
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text after `N. ` on a `- [ ]` / `- [x]` plan step line, or `None` when
/// the line is not a numbered step.
fn step_headline(line: &str) -> Option<String> {
    let rest = line.strip_prefix("- [")?;
    let mut chars = rest.chars();
    match chars.next() {
        Some(' ') | Some('x') | Some('X') => {}
        _ => return None,
    }
    let rest = chars.as_str().strip_prefix("] ")?;
    let digits = rest.find('.').filter(|&index| {
        index > 0 && index <= 4 && rest[..index].chars().all(|c| c.is_ascii_digit())
    })?;
    let text = rest[digits + 1..].trim_start();
    (!text.is_empty()).then(|| text.to_string())
}

/// The step-spec texts in a plan document: every numbered `- [ ]` / `- [x]`
/// step line plus its indented continuation paragraphs, markdown emphasis
/// stripped. This is the same text `team_dispatch` classifies, so the eval
/// measures Laya on what it actually sees.
pub fn plan_step_texts(markdown: &str) -> Vec<String> {
    let mut steps: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        let indented = line.len() - trimmed.len() >= 2;
        if let Some(headline) = step_headline(trimmed) {
            if let Some(text) = current.take() {
                steps.push(text);
            }
            current = Some(headline);
            continue;
        }
        let mut ends_step = false;
        if let Some(text) = current.as_mut() {
            if trimmed.is_empty() {
                // A blank line may separate a step from its continuation.
            } else if indented && !trimmed.starts_with("- ") && !trimmed.starts_with('#') {
                text.push(' ');
                text.push_str(trimmed);
            } else {
                // A top-level bullet, heading or paragraph ends the step.
                ends_step = true;
            }
        }
        if ends_step {
            if let Some(text) = current.take() {
                steps.push(text);
            }
        }
    }
    if let Some(text) = current.take() {
        steps.push(text);
    }
    steps
        .into_iter()
        .map(|text| strip_markdown(&text))
        .filter(|text| !text.is_empty())
        .collect()
}

/// The task texts a team review records under its `## Tasks` heading — one
/// per bullet, the leading backticked worker id and the trailing
/// `- model ...` metadata stripped. Bullets under any other heading are not
/// tasks.
pub fn review_task_texts(markdown: &str) -> Vec<String> {
    let mut in_tasks = false;
    let mut tasks = Vec::new();
    for line in markdown.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("## ") {
            in_tasks = heading.trim().eq_ignore_ascii_case("tasks");
            continue;
        }
        if !in_tasks {
            continue;
        }
        let Some(bullet) = trimmed.strip_prefix("- ") else {
            continue;
        };
        let head = match bullet.split_once(" - ") {
            Some((head, _metadata)) => head,
            None => bullet,
        };
        // A task bullet opens with the worker's backticked id; the
        // descriptive name after it is the task text.
        let head = match head.strip_prefix('`') {
            Some(rest) => rest.split_once('`').map_or(head, |(_id, tail)| tail.trim()),
            None => head,
        };
        let text = strip_markdown(head);
        if !text.is_empty() {
            tasks.push(text);
        }
    }
    tasks
}

/// The `--history` corpus: every mined plan step and review task, unlabelled
/// — they feed the routed share, while the labelled corpora feed accuracy.
pub fn history_corpus(plans: &[String], reviews: &[String]) -> Vec<EvalCase> {
    let mut cases = Vec::new();
    for plan in plans {
        cases.extend(
            plan_step_texts(plan)
                .into_iter()
                .map(|text| EvalCase { text, expected: None }),
        );
    }
    for review in reviews {
        cases.extend(
            review_task_texts(review)
                .into_iter()
                .map(|text| EvalCase { text, expected: None }),
        );
    }
    cases
}

/// The cases the dispatch log already labels: a worker's routed text joined
/// to its derived outcome label (design §4.8). The log does not record which
/// labels were weak, so every labelled outcome is mined. Outcome rows carry
/// tier ids — legacy ones (`simple` / `average` / `difficult`) are converted
/// on read — mapped onto the Laya labels ([`logged_tier_label`]); anything
/// that is not a pickable tier (`escalate`, `custom`) is not a case.
pub fn outcome_cases(rows: &[DispatchRoutingRow]) -> Vec<EvalCase> {
    let mut texts: BTreeMap<&str, &str> = BTreeMap::new();
    for row in rows {
        if let DispatchRoutingRow::Route { worker_id, text, skip: None, .. } = row {
            texts.insert(worker_id.as_str(), text.as_str());
        }
    }
    let mut cases = Vec::new();
    for row in rows {
        if let DispatchRoutingRow::Outcome { worker_id, label: Some(label), .. } = row {
            let Some(label) = logged_tier_label(label) else {
                continue;
            };
            if let Some(text) = texts.get(worker_id.as_str()) {
                cases.push(EvalCase {
                    text: (*text).to_string(),
                    expected: Some(label.to_string()),
                });
            }
        }
    }
    cases
}

/// The Laya label for a tier id stored in a log row, converting legacy ids on
/// the way (`simple` → `trivial`, `average` → `routine`, `difficult` →
/// `high`); `None` for anything that is not a pickable tier — `escalate` (an
/// escalation is never a training label), `custom`, and unknown strings. The
/// two sanctioned mappings composed ([`TierLadder::convert_old_id`] then
/// [`route_question::label_for_tier`]): nothing maps around them.
pub fn logged_tier_label(tier: &str) -> Option<&'static str> {
    let converted = TierLadder::convert_old_id(tier).unwrap_or(tier);
    route_question::label_for_tier(converted)
}

/// The `--first-prompt` corpus: plain-language first-prompt twins of `cases` —
/// the same work phrased as a chat request, which is the text the kernel's
/// first-prompt route reads (design §4.12).
pub fn first_prompt_twins(cases: &[EvalCase]) -> Vec<EvalCase> {
    cases
        .iter()
        .map(|case| {
            let plain = strip_markdown(&case.text);
            let plain = plain.trim_end_matches(['.', ':', ';']).trim();
            EvalCase {
                text: format!("Can you {plain}?"),
                expected: case.expected.clone(),
            }
        })
        .collect()
}

/// Whether `label` is one of the four labels and is offered.
fn is_offered_label(label: &str, offered: OfferedLabels) -> bool {
    match label {
        route_question::LABEL_TRIVIAL => offered.trivial,
        route_question::LABEL_ROUTINE => offered.routine,
        route_question::LABEL_INVOLVED => offered.involved,
        route_question::LABEL_HARD => offered.hard,
        _ => false,
    }
}

/// The offered label an answer's label maps onto: an offered label passes
/// through, an un-offered one folds up onto the nearest offered label (the
/// kernel's §4.3 folding), and a label outside the ladder is no answer.
fn fold_label(label: &str, offered: OfferedLabels) -> Option<String> {
    if is_offered_label(label, offered) {
        return Some(label.to_string());
    }
    route_question::label_above(label, offered).map(str::to_string)
}

/// One case's classification result: what Laya named, how sure, and the tier
/// the case should have got.
#[derive(Clone, Debug, PartialEq)]
pub struct CaseScore {
    /// The text handed to Laya.
    pub text: String,
    /// The tier the case should get; `None` = it must not clear the gate.
    pub expected: Option<String>,
    /// The offered label Laya named, `None` for no answer.
    pub label: Option<String>,
    /// The gated confidence — the top option's probability when the backend
    /// reported a distribution, else the pick's confidence (`None` for no
    /// answer).
    pub confidence: Option<f64>,
}

impl CaseScore {
    /// The tier a correct answer must name under `offered`: an expected label
    /// that is not offered folds onto its offered neighbour, exactly as
    /// Laya's answer does, so a two-label run is not penalised for the
    /// missing rung.
    pub fn expectation(&self, offered: OfferedLabels) -> Option<String> {
        self.expected.as_deref().and_then(|label| fold_label(label, offered))
    }

    /// Whether the answer named a tier and cleared `gate`.
    pub fn routed_at(&self, gate: f64) -> bool {
        self.label.is_some() && self.confidence.is_some_and(|confidence| confidence >= gate)
    }
}

/// One row of the threshold table.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ThresholdRow {
    /// The gate this row measured.
    pub threshold: f64,
    /// How many cases cleared it.
    pub routed: usize,
    /// How many of those named the expected tier.
    pub correct: usize,
    /// `routed / cases` (`0.0` for an empty corpus).
    pub routed_share: f64,
    /// `correct / routed` (`0.0` when nothing routed).
    pub accuracy: f64,
}

/// The swept threshold table: for every gate, the share of cases routed and
/// the accuracy on the routed ones.
pub fn threshold_table(scores: &[CaseScore], offered: OfferedLabels) -> Vec<ThresholdRow> {
    let mut table = Vec::with_capacity(GATE_COUNT);
    for threshold in sweep_gates() {
        let mut routed = 0;
        let mut correct = 0;
        for score in scores {
            if !score.routed_at(threshold) {
                continue;
            }
            routed += 1;
            if score.label == score.expectation(offered) {
                correct += 1;
            }
        }
        table.push(ThresholdRow {
            threshold,
            routed,
            correct,
            routed_share: if scores.is_empty() {
                0.0
            } else {
                routed as f64 / scores.len() as f64
            },
            accuracy: if routed == 0 { 0.0 } else { correct as f64 / routed as f64 },
        });
    }
    table
}

/// The lowest swept gate that keeps at least [`TARGET_ACCURACY`] on routed
/// cases — the suggested `min_confidence_<n>` (design §4.8). `None` when no
/// gate reaches the floor, in which case the provisional default stands.
pub fn suggested_gate(table: &[ThresholdRow]) -> Option<f64> {
    table
        .iter()
        .find(|row| row.routed > 0 && row.accuracy >= TARGET_ACCURACY)
        .map(|row| row.threshold)
}

/// One case the default gate gets wrong: a wrong tier on a routed case, or a
/// case with an expected tier that never cleared the gate.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Miss {
    /// The case's text.
    pub text: String,
    /// The tier the case should get.
    pub expected: Option<String>,
    /// The label Laya named, `None` for no answer.
    pub got: Option<String>,
    /// Laya's confidence, `None` for no answer.
    pub confidence: Option<f64>,
}

/// The kNN overlay's side of an eval: its coverage and accuracy on the same
/// cases, then the combined kNN+Laya policy that dispatch actually runs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KnnEvalReport {
    /// How many labelled workers the overlay had indexed.
    pub indexed_rows: usize,
    /// Cases where the overlay's vote cleared the share gate.
    pub answered: usize,
    /// Of those, how many named the expected (folded) tier.
    pub correct: usize,
    /// `correct / answered` (`0.0` when the overlay never answered).
    pub accuracy: f64,
    /// Laya-only: cases that cleared the default gate.
    pub laya_routed: usize,
    /// Laya-only: of those, how many named the expected tier.
    pub laya_correct: usize,
    /// `laya_correct / laya_routed` (`0.0` when nothing routed).
    pub laya_accuracy: f64,
    /// kNN+Laya: cases where either the overlay answered or Laya cleared its
    /// gate.
    pub combined_answered: usize,
    /// kNN+Laya: of those, how many named the expected tier.
    pub combined_correct: usize,
    /// `combined_correct / combined_answered`.
    pub combined_accuracy: f64,
}

/// One offered-label count's report.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EvalReport {
    /// How many labels were offered (4, 3 or 2).
    pub labels: usize,
    /// The default gate for that count
    /// ([`route_question::default_min_confidence`]).
    pub default_gate: f64,
    /// The swept threshold table.
    pub table: Vec<ThresholdRow>,
    /// The suggested gate, when one reached the accuracy floor.
    pub suggested: Option<f64>,
    /// The mismatches at [`default_gate`](Self::default_gate).
    pub misses: Vec<Miss>,
    /// The overlay comparison, when the eval had a live [`RouteKnn`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knn: Option<KnnEvalReport>,
}

impl EvalReport {
    /// The table row for `gate`, when the sweep contains it.
    pub fn row_at(&self, gate: f64) -> Option<&ThresholdRow> {
        self.table
            .iter()
            .find(|row| (row.threshold - gate).abs() < 1e-9)
    }
}

/// Build one offered-label count's report: the table, the suggestion and the
/// misses at the default gate.
pub fn report(scores: &[CaseScore], offered: OfferedLabels) -> EvalReport {
    let labels = offered.count();
    let default_gate = route_question::default_min_confidence(labels);
    let table = threshold_table(scores, offered);
    let suggested = suggested_gate(&table);
    let misses = scores
        .iter()
        .filter_map(|score| {
            let expected = score.expectation(offered);
            let routed = score.routed_at(default_gate);
            let wrong = match (&expected, &score.label) {
                (Some(want), Some(got)) => want != got,
                // An expected tier with no answer never cleared the gate.
                (Some(_), None) => true,
                // A vague case that routed is a false route.
                (None, Some(_)) => true,
                (None, None) => false,
            };
            (routed && wrong || (!routed && expected.is_some())).then(|| Miss {
                text: score.text.clone(),
                expected,
                got: score.label.clone(),
                confidence: score.confidence,
            })
        })
        .collect();
    EvalReport {
        labels,
        default_gate,
        table,
        suggested,
        misses,
        knn: None,
    }
}

/// Attach the overlay comparison to a report built by [`report`].
pub fn report_with_knn(
    scores: &[CaseScore],
    offered: OfferedLabels,
    knn: Option<KnnEvalReport>,
) -> EvalReport {
    let mut report = report(scores, offered);
    report.knn = knn;
    report
}

/// The label a kNN tier vote names, for comparison with a case's expected
/// label. Votes carry ladder tier ids ([`RouteKnnVote::tier`]), already
/// converted from legacy ids when the row was indexed, so this is a straight
/// delegation to the kernel's only label↔tier mapping.
fn label_for_tier(tier: &str) -> Option<&'static str> {
    route_question::label_for_tier(tier)
}

/// Score the kNN overlay and the combined kNN+Laya policy on the same cases.
///
/// The overlay answers when its vote clears `min_share` after at least
/// `min_rows` labelled workers (exactly dispatch's rule); otherwise the case
/// falls back to Laya at its default gate. The hand set is a fixed prompt set,
/// so this is coverage/accuracy where the overlay answered; log-derived cases
/// are the caller's choice and are not treated as leave-one-out here (the
/// eval's report is a sample, not a training fit).
pub async fn evaluate_knn(
    cases: &[EvalCase],
    scores: &[CaseScore],
    offered: OfferedLabels,
    knn: &RouteKnn,
    min_rows: usize,
    min_share: f64,
) -> KnnEvalReport {
    let default_gate = route_question::default_min_confidence(offered.count());
    let indexed_rows = knn.indexed_rows().await;
    let mut answered = 0;
    let mut correct = 0;
    let mut laya_routed = 0;
    let mut laya_correct = 0;
    let mut combined_answered = 0;
    let mut combined_correct = 0;
    for (index, score) in scores.iter().enumerate() {
        let expected = score.expectation(offered);
        let vote = match cases.get(index) {
            Some(case) => knn
                .classify(&case.text, offered, min_rows)
                .await
                .filter(|vote| vote.share >= min_share),
            None => None,
        };
        let knn_label = vote.as_ref().and_then(|vote| label_for_tier(&vote.tier));
        if let Some(label) = knn_label {
            answered += 1;
            if expected.as_deref() == Some(label) {
                correct += 1;
            }
        }
        let laya_cleared = score.routed_at(default_gate);
        if laya_cleared {
            laya_routed += 1;
            if score.label == expected {
                laya_correct += 1;
            }
        }
        // The combined policy: the overlay's answer wins when it cleared;
        // otherwise Laya's gated answer decides.
        let chosen: Option<String> = match knn_label {
            Some(label) => Some(label.to_string()),
            None if laya_cleared => score.label.clone(),
            None => None,
        };
        if chosen.is_some() {
            combined_answered += 1;
            if chosen.as_deref() == expected.as_deref() {
                combined_correct += 1;
            }
        }
    }
    let share = |part: usize, whole: usize| {
        if whole == 0 {
            0.0
        } else {
            part as f64 / whole as f64
        }
    };
    KnnEvalReport {
        indexed_rows,
        answered,
        correct,
        accuracy: share(correct, answered),
        laya_routed,
        laya_correct,
        laya_accuracy: share(laya_correct, laya_routed),
        combined_answered,
        combined_correct,
        combined_accuracy: share(combined_correct, combined_answered),
    }
}

/// One case the routing log proves the tier for — a worker's dispatched step
/// text and the last real tier label anyone gave that worker (plan d4d7605c).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProvenCase {
    /// The step text the worker was dispatched with.
    pub text: String,
    /// `sha256(text)` — the same case id a log row's `text_sha256` and a kNN
    /// entry's `text_sha` carry, so the leave-one-out query can exclude it.
    pub text_sha: String,
    /// The proven ladder tier: `trivial`, `routine`, `medium` or `high`.
    pub expected: String,
}

/// The ladder tier a stored label names, through the two sanctioned mappings
/// only: [`logged_tier_label`] converts legacy ids (`simple`, `average`,
/// `difficult`) and refuses whatever the ladder cannot route to — `escalate`
/// (never a training label), `custom` and unknown strings — and
/// [`route_question::tier_for_label`] gives the tier id back.
fn proven_tier(label: &str) -> Option<&'static str> {
    logged_tier_label(label).and_then(route_question::tier_for_label)
}

/// The cases the dispatch log proves a tier for: one per worker, the label
/// being the LAST real one that worker got — an `outcome` label, a reroute's
/// `to_tier` (a `custom` destination is not a tier) or a `lead_override`'s
/// `lead_tier`. Legacy ids convert; an `escalate` row is dropped rather than
/// counted, so an earlier real label still stands. Imported `label_import`
/// rows are never cases: they are training data, not proof.
///
/// The text is the one the overlay indexes for that worker — its last route
/// row that is not a fix-downshift row (review.rs reuses the worker id there
/// for the finding text) and is not empty — so the leave-one-out query
/// excludes exactly the entry that worker's real label sits on.
pub fn proven_cases(rows: &[DispatchRoutingRow]) -> Vec<ProvenCase> {
    let mut texts: BTreeMap<&str, &str> = BTreeMap::new();
    for row in rows {
        let DispatchRoutingRow::Route { worker_id, text, skip, .. } = row else {
            continue;
        };
        if skip
            .as_deref()
            .is_some_and(|skip| skip.starts_with("fix_downshift"))
            || text.trim().is_empty()
        {
            continue;
        }
        texts.insert(worker_id.as_str(), text.as_str());
    }
    let mut labels: BTreeMap<&str, &'static str> = BTreeMap::new();
    for row in rows {
        let (worker_id, label) = match row {
            DispatchRoutingRow::Outcome { worker_id, label: Some(label), .. } => {
                (worker_id.as_str(), label.as_str())
            }
            DispatchRoutingRow::LeadReroute { worker_id, to_tier, .. }
            | DispatchRoutingRow::UserReroute { worker_id, to_tier, .. } => {
                (worker_id.as_str(), to_tier.as_str())
            }
            DispatchRoutingRow::LeadOverride { worker_id, lead_tier, .. } => {
                (worker_id.as_str(), lead_tier.as_str())
            }
            _ => continue,
        };
        if let Some(tier) = proven_tier(label) {
            labels.insert(worker_id, tier);
        }
    }
    texts
        .into_iter()
        .filter_map(|(worker, text)| {
            Some(ProvenCase {
                text: text.to_string(),
                text_sha: text_sha256(text),
                expected: labels.get(worker)?.to_string(),
            })
        })
        .collect()
}

/// The histogram bucket for a case no answer named.
const NO_ANSWER: &str = "none";

/// The `knn_min_share` values the proven eval sweeps — from half the vote to
/// the shipped default gate.
const PROVEN_MIN_SHARES: [f64; 4] = [0.5, 0.6, 0.7, 0.8];

/// One policy's score over the proven cases.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TierScore {
    /// Cases the policy answered.
    pub answered: usize,
    /// Of those, how many named the proven tier exactly.
    pub correct: usize,
    /// `correct / answered` (`0.0` when nothing was answered).
    pub exact: f64,
    /// The share of the answered cases at most one rung off
    /// (`0.0` when nothing was answered).
    pub within_one: f64,
}

impl TierScore {
    /// A score from the answered count, the exact count and the within-one
    /// count.
    fn new(answered: usize, correct: usize, within_one: usize) -> Self {
        let share = |part: usize| {
            if answered == 0 {
                0.0
            } else {
                part as f64 / answered as f64
            }
        };
        Self {
            answered,
            correct,
            exact: share(correct),
            within_one: share(within_one),
        }
    }
}

/// One point of the kNN coverage/exact sweep: what the overlay's leave-one-out
/// vote would answer at `min_share`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KnnSweepRow {
    /// The vote share an answer had to clear.
    pub min_share: f64,
    /// Cases the overlay answered.
    pub answered: usize,
    /// Of those, how many named the proven tier exactly.
    pub correct: usize,
}

/// One expected/got pair of [`ProvenReport::confusion_laya`] as JSON sees it:
/// a JSON object cannot key on a pair, so the map serializes as a list.
#[derive(Serialize)]
struct ConfusionRow<'a> {
    /// The proven tier.
    expected: &'a str,
    /// The tier Laya answered (or [`NO_ANSWER`]).
    got: &'a str,
    /// How many cases fell in this cell.
    count: usize,
}

/// Serialize the confusion map as a list of `{expected, got, count}` rows.
fn serialize_confusion<S: serde::Serializer>(
    confusion: &BTreeMap<(String, String), usize>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeSeq as _;
    let mut rows = serializer.serialize_seq(Some(confusion.len()))?;
    for ((expected, got), count) in confusion {
        rows.serialize_element(&ConfusionRow {
            expected,
            got,
            count: *count,
        })?;
    }
    rows.end()
}

/// The honest tier report: how Laya does on the dispatch log's REAL proven
/// tiers, how the kNN overlay does on the same cases with each case excluded
/// from its own vote, and what the combined dispatch policy does (plan
/// d4d7605c). Imported `label_import` rows never appear here — they are
/// training data, not proof — and the tier scores therefore measure exactly
/// what a data import can improve.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProvenReport {
    /// Cases scored (a case whose text is empty is skipped, see `skipped`).
    pub cases: usize,
    /// Cases skipped because their text is empty.
    pub skipped: usize,
    /// How many cases each proven tier has: `trivial`..`high`.
    pub by_expected: BTreeMap<String, usize>,
    /// Laya on every case it named a tier for, its gate not applied.
    pub laya: TierScore,
    /// Laya at its default gate for the offered set.
    pub laya_gated: TierScore,
    /// How often Laya named each tier ([`NO_ANSWER`] = it named none).
    pub laya_answer_histogram: BTreeMap<String, usize>,
    /// The overlay's coverage and exact share at each swept `min_share`.
    pub knn_sweep: Vec<KnnSweepRow>,
    /// The combined policy (kNN when its vote clears the shipped default share,
    /// else Laya's gated answer).
    pub combined_at_default_share: TierScore,
    /// What Laya answered where: `(proven tier, its answer or [`NO_ANSWER`])`.
    #[serde(serialize_with = "serialize_confusion")]
    pub confusion_laya: BTreeMap<(String, String), usize>,
    /// Of the neighbours the overlay's votes drew on, the share that carried an
    /// imported `label_import` label rather than a real one.
    pub knn_imported_vote_share: f64,
}

/// The ladder tier `tier` folds onto under `offered`: an un-offered rung folds
/// up onto its nearest offered neighbour, exactly as every answer does, so a
/// reduced offered set is not scored as a miss.
fn folded_tier(tier: &str, offered: OfferedLabels) -> Option<String> {
    let label = label_for_tier(tier)?;
    let folded = fold_label(label, offered)?;
    route_question::tier_for_label(&folded).map(str::to_string)
}

/// Whether two ladder tiers are at most one rung apart on the kernel's own
/// ladder order (`trivial`, `routine`, `medium`, `high`).
fn within_one_rung(left: &str, right: &str) -> bool {
    let rank = |tier: &str| TIER_IDS.iter().position(|id| *id == tier);
    match (rank(left), rank(right)) {
        (Some(left), Some(right)) => left.abs_diff(right) <= 1,
        _ => false,
    }
}

/// Score Laya and the kNN overlay on the log's proven tiers, with every case
/// queried leave-one-out: the overlay answers each case with its own text's
/// entry excluded, so a case can never vote for itself and duplicate texts
/// cannot leak into their own answer (plan d4d7605c).
///
/// The combined row is the shipped default `knn_min_share` from
/// [`RoutingSettings::default`] — the sweep above it shows the neighbours of
/// that gate. `min_rows` is passed through to the overlay, whose floor counts
/// REAL labelled workers only.
pub async fn evaluate_proven(
    cases: &[ProvenCase],
    laya: &dyn Classifier,
    knn: &RouteKnn,
    offered: OfferedLabels,
    min_rows: usize,
) -> ProvenReport {
    let default_gate = route_question::default_min_confidence(offered.count());
    let default_share = RoutingSettings::default().knn_min_share;
    let scored: Vec<&ProvenCase> = cases
        .iter()
        .filter(|case| !case.text.trim().is_empty())
        .collect();
    let skipped = cases.len() - scored.len();
    let eval_cases: Vec<EvalCase> = scored
        .iter()
        .map(|case| EvalCase {
            text: case.text.clone(),
            expected: label_for_tier(&case.expected).map(str::to_string),
        })
        .collect();
    let scores = classify_corpus(laya, offered, &eval_cases).await;

    let mut by_expected: BTreeMap<String, usize> = BTreeMap::new();
    let mut histogram: BTreeMap<String, usize> = BTreeMap::new();
    let mut confusion: BTreeMap<(String, String), usize> = BTreeMap::new();
    let (mut laya_answered, mut laya_correct, mut laya_within) = (0, 0, 0);
    let (mut gated_answered, mut gated_correct, mut gated_within) = (0, 0, 0);
    let (mut combined_answered, mut combined_correct, mut combined_within) = (0, 0, 0);
    let mut sweep: Vec<KnnSweepRow> = PROVEN_MIN_SHARES
        .iter()
        .map(|min_share| KnnSweepRow {
            min_share: *min_share,
            answered: 0,
            correct: 0,
        })
        .collect();
    let (mut imported, mut neighbours) = (0usize, 0usize);

    for (index, case) in scored.iter().enumerate() {
        let expected = folded_tier(&case.expected, offered).unwrap_or_else(|| case.expected.clone());
        *by_expected.entry(expected.clone()).or_default() += 1;
        let score = scores.get(index);
        let answer: Option<String> = score
            .and_then(|score| score.label.as_deref())
            .and_then(route_question::tier_for_label)
            .map(str::to_string);
        *histogram
            .entry(answer.clone().unwrap_or_else(|| NO_ANSWER.to_string()))
            .or_default() += 1;
        *confusion
            .entry((
                expected.clone(),
                answer.clone().unwrap_or_else(|| NO_ANSWER.to_string()),
            ))
            .or_default() += 1;
        if let Some(answer) = &answer {
            laya_answered += 1;
            if *answer == expected {
                laya_correct += 1;
            }
            if within_one_rung(&expected, answer) {
                laya_within += 1;
            }
        }
        let gated = score.is_some_and(|score| score.routed_at(default_gate));
        if gated {
            if let Some(answer) = &answer {
                gated_answered += 1;
                if *answer == expected {
                    gated_correct += 1;
                }
                if within_one_rung(&expected, answer) {
                    gated_within += 1;
                }
            }
        }

        // One leave-one-out query per case; every swept share reads that vote.
        let vote = knn
            .classify_excluding(&case.text, offered, min_rows, &case.text_sha)
            .await;
        if let Some(vote) = &vote {
            imported += vote.imported_votes;
            neighbours += vote.k;
            for row in sweep.iter_mut() {
                if vote.share >= row.min_share {
                    row.answered += 1;
                    if vote.tier == expected {
                        row.correct += 1;
                    }
                }
            }
        }
        let chosen: Option<String> = match &vote {
            Some(vote) if vote.share >= default_share => Some(vote.tier.clone()),
            _ if gated => answer.clone(),
            _ => None,
        };
        if let Some(chosen) = chosen {
            combined_answered += 1;
            if chosen == expected {
                combined_correct += 1;
            }
            if within_one_rung(&expected, &chosen) {
                combined_within += 1;
            }
        }
    }

    ProvenReport {
        cases: scored.len(),
        skipped,
        by_expected,
        laya: TierScore::new(laya_answered, laya_correct, laya_within),
        laya_gated: TierScore::new(gated_answered, gated_correct, gated_within),
        laya_answer_histogram: histogram,
        knn_sweep: sweep,
        combined_at_default_share: TierScore::new(
            combined_answered,
            combined_correct,
            combined_within,
        ),
        confusion_laya: confusion,
        knn_imported_vote_share: if neighbours == 0 {
            0.0
        } else {
            imported as f64 / neighbours as f64
        },
    }
}

/// Score one case's answer: an un-offered label in the answer folds onto the
/// nearest offered one; any other label counts as no answer. The score
/// carries the top option's probability, the number the gates are calibrated
/// on (`route_question::answer_confidence`).
fn score_case(case: &EvalCase, answer: Option<&Answer>, offered: OfferedLabels) -> CaseScore {
    let (label, confidence) = match answer {
        Some(choice @ Answer::Choice { label, .. }) => (
            fold_label(label, offered),
            Some(route_question::answer_confidence(choice)),
        ),
        _ => (None, None),
    };
    CaseScore {
        text: case.text.clone(),
        expected: case.expected.clone(),
        label,
        confidence,
    }
}

/// Ask Laya about every case, one prompt at a time, and collect the answers.
pub async fn classify_corpus(
    classifier: &dyn Classifier,
    offered: OfferedLabels,
    cases: &[EvalCase],
) -> Vec<CaseScore> {
    let Some(question) = route_question::route_question(offered) else {
        return Vec::new();
    };
    let mut scores = Vec::with_capacity(cases.len());
    for case in cases {
        let answer = classifier.classify(&case.text, &question).await;
        scores.push(score_case(case, answer.as_ref(), offered));
    }
    scores
}

/// Consecutive cases Laya may answer nothing at all before the check calls
/// the classifier dead.
const DEAD_AFTER_MISSES: usize = 5;

/// [`classify_corpus`] with progress and a dead-classifier guard: every scored
/// case calls `on_answer`, and [`DEAD_AFTER_MISSES`] consecutive cases with no
/// answer at all fail the run instead of scoring a wall of silence as a bad
/// Laya. A `Some` answer resets the count.
async fn classify_checked(
    classifier: &dyn Classifier,
    offered: OfferedLabels,
    cases: &[EvalCase],
    on_answer: &(dyn Fn() + Send + Sync),
) -> Result<Vec<CaseScore>, String> {
    let Some(question) = route_question::route_question(offered) else {
        return Ok(Vec::new());
    };
    let mut scores = Vec::with_capacity(cases.len());
    let mut misses = 0;
    for case in cases {
        let answer = classifier.classify(&case.text, &question).await;
        misses = if answer.is_some() { 0 } else { misses + 1 };
        if misses >= DEAD_AFTER_MISSES {
            return Err("Laya stopped answering".to_string());
        }
        scores.push(score_case(case, answer.as_ref(), offered));
        on_answer();
    }
    Ok(scores)
}

/// Run the automatic Laya check: the hand set through the four-, three- and
/// two-label questions, reporting `on_progress(done, total)` after every
/// answer. Fails when Laya stops answering or answers fewer than 90% of the
/// four-label cases; a failure carries no record, so the caller writes nothing
/// and the stored gates stand.
pub async fn run_check(
    classifier: &dyn Classifier,
    on_progress: &(dyn Fn(usize, usize) + Send + Sync),
) -> Result<EvalRecord, String> {
    let cases = parse_hand_set(HAND_SET_JSONL)?;
    let total = 3 * cases.len();
    let done = AtomicUsize::new(0);
    let on_answer = || {
        let finished = done.fetch_add(1, Ordering::SeqCst) + 1;
        on_progress(finished, total);
    };
    // The offered sets the eval has always used:
    // the four-label question dispatch actually asks, the interim three-label
    // shape, and the extremes with both middles folded into `hard`.
    let four_offered = OfferedLabels { trivial: true, routine: true, involved: true, hard: true };
    let three_offered = OfferedLabels { trivial: true, routine: true, involved: false, hard: true };
    let two_offered = OfferedLabels { trivial: true, routine: false, involved: false, hard: true };
    let four_scores = classify_checked(classifier, four_offered, &cases, &on_answer).await?;
    let answered = four_scores.iter().filter(|score| score.label.is_some()).count();
    if answered * 10 < cases.len() * 9 {
        return Err(format!(
            "Laya answered only {answered} of {} test tasks",
            cases.len()
        ));
    }
    let three_scores = classify_checked(classifier, three_offered, &cases, &on_answer).await?;
    let two_scores = classify_checked(classifier, two_offered, &cases, &on_answer).await?;
    Ok(eval_record(
        &report(&four_scores, four_offered),
        &report(&three_scores, three_offered),
        &report(&two_scores, two_offered),
    ))
}

/// `<training_dir>/route_eval.json`: the last eval's suggestions, which the
/// Laya page shows beside the gates (design §4.8).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalRecord {
    /// The day the eval ran (`YYYY-MM-DD`, UTC).
    pub date: String,
    /// The suggested four-label gate, when the sweep reached the floor (the
    /// run dispatch actually makes: every pickable tier is offered).
    #[serde(default)]
    pub min_confidence_4: Option<f64>,
    /// The suggested three-label gate, when the sweep reached the floor.
    #[serde(default)]
    pub min_confidence_3: Option<f64>,
    /// The suggested two-label gate.
    #[serde(default)]
    pub min_confidence_2: Option<f64>,
    /// The share of the four-label corpus that routed at the suggested gate.
    #[serde(default)]
    pub routed_share: Option<f64>,
    /// The accuracy on the routed four-label prompts at the suggested gate.
    #[serde(default)]
    pub accuracy: Option<f64>,
    /// The fingerprint of the inputs this check ran on ([`eval_fingerprint`]);
    /// absent on records written before the check ran itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}

/// The eval record's file: `~/.mnemo/laya/training/route_eval.json`.
pub fn route_eval_path() -> PathBuf {
    training_log_dir().join("route_eval.json")
}

/// Read the last eval record; a missing or unreadable file is no record.
pub fn load_eval_record() -> Option<EvalRecord> {
    load_eval_record_at(&route_eval_path())
}

/// Write the eval record, creating the training directory.
pub fn save_eval_record(record: &EvalRecord) -> Result<(), String> {
    save_eval_record_at(&route_eval_path(), record)
}

/// Read the eval record at `path`; a missing or unreadable file is no record.
/// Tests pass a temp path, so the real `route_eval.json` is never touched.
pub fn load_eval_record_at(path: &Path) -> Option<EvalRecord> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Write the eval record to `path`, creating its directory.
pub fn save_eval_record_at(path: &Path, record: &EvalRecord) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let encoded = serde_json::to_string_pretty(record)
        .map_err(|error| format!("cannot encode the eval record: {error}"))?;
    std::fs::write(path, encoded).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// Build the record from the three runs (four-, three- and two-label),
/// dated today. The stored share and accuracy are the four-label run's —
/// the question dispatch actually asks — at the gate the sweep suggested
/// (the default when it suggested none).
pub fn eval_record(four: &EvalReport, three: &EvalReport, two: &EvalReport) -> EvalRecord {
    let gate = four.suggested.unwrap_or(four.default_gate);
    let row = four.row_at(gate);
    EvalRecord {
        date: today_utc(),
        min_confidence_4: four.suggested,
        min_confidence_3: three.suggested,
        min_confidence_2: two.suggested,
        routed_share: row.map(|row| row.routed_share),
        accuracy: row.map(|row| row.accuracy),
        fingerprint: None,
    }
}

/// The check's fingerprint: the hand set's bytes and Laya's checkpoint stamp,
/// hashed. The eval is deterministic for those inputs, so a record carrying
/// this fingerprint needs no re-run.
pub fn eval_fingerprint(checkpoint_stamp: &str) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(HAND_SET_JSONL.as_bytes());
    hasher.update(b"\n");
    hasher.update(checkpoint_stamp.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether a check has to run: only a record whose fingerprint matches the
/// current one still describes the current inputs.
pub fn needs_check(record: Option<&EvalRecord>, fingerprint: &str) -> bool {
    record.is_none_or(|record| record.fingerprint.as_deref() != Some(fingerprint))
}

/// Apply a record's suggested gates onto `settings`: a gate the record
/// suggests replaces the stored one, a gate it has no suggestion for keeps
/// what the file holds (exactly the old Apply button's rule). Nothing else in
/// `settings` is touched.
pub fn apply_suggested_gates(settings: &mut RoutingSettings, record: &EvalRecord) {
    if let Some(gate) = record.min_confidence_4 {
        settings.min_confidence_4 = gate;
    }
    if let Some(gate) = record.min_confidence_3 {
        settings.min_confidence_3 = gate;
    }
    if let Some(gate) = record.min_confidence_2 {
        settings.min_confidence_2 = gate;
    }
}

/// One line describing a finished check: how much of the test set Laya
/// confidently routed and how often that was right. A record with no shares
/// (no gate reached the floor) still finished.
pub fn check_summary(record: &EvalRecord) -> String {
    match (record.routed_share, record.accuracy) {
        (Some(routed), Some(right)) => format!(
            "Confident on {:.0}% of test tasks, {:.0}% of those right",
            routed * 100.0,
            right * 100.0
        ),
        _ => "Check finished".to_string(),
    }
}

/// Format epoch seconds as a UTC calendar date (`YYYY-MM-DD`) — Howard
/// Hinnant's `civil_from_days`, exact for the full day range (the crate has
/// no chrono dependency; mirrors `src/memory/knowledge.rs`).
fn format_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

/// Today's UTC calendar date (`YYYY-MM-DD`) — the eval record's stamp.
pub fn today_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    format_date(secs)
}
#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use mnemo::memory::classifier::Question;

    use super::*;
    use crate::mnemo2::dispatch_routing::RoutingMode;

    /// The four-label run: the question dispatch actually asks (design §5.1
    /// — all four are offered whenever routing runs).
    fn four() -> OfferedLabels {
        OfferedLabels { trivial: true, routine: true, involved: true, hard: true }
    }

    /// The three-label run: the interim `EnabledTiers` shape, without the new
    /// middle rung.
    fn three() -> OfferedLabels {
        OfferedLabels { trivial: true, routine: true, involved: false, hard: true }
    }

    fn two() -> OfferedLabels {
        OfferedLabels { trivial: true, routine: false, involved: false, hard: true }
    }

    fn score(text: &str, expected: Option<&str>, label: Option<&str>, confidence: f64) -> CaseScore {
        CaseScore {
            text: text.to_string(),
            expected: expected.map(str::to_string),
            label: label.map(str::to_string),
            confidence: Some(confidence),
        }
    }

    fn route_row(worker: &str, text: &str, skip: Option<&str>) -> DispatchRoutingRow {
        DispatchRoutingRow::Route {
            ts: 1,
            worker_id: worker.to_string(),
            plan_id: "plan".to_string(),
            step: 1,
            mode: RoutingMode::Shadow,
            label: "routine".to_string(),
            tier: Some("routine".to_string()),
            confidence: 0.6,
            probabilities: BTreeMap::new(),
            threshold: 0.475,
            cleared: true,
            lead_tier: Some("routine".to_string()),
            ran_tier: Some("routine".to_string()),
            ran_model: None,
            text_sha256: String::new(),
            text: text.to_string(),
            skip: skip.map(str::to_string),
            source: Some("laya".to_string()),
            knn_label: None,
            knn_share: None,
            knn_k: None,
        }
    }

    fn outcome_row(worker: &str, label: Option<&str>) -> DispatchRoutingRow {
        DispatchRoutingRow::Outcome {
            ts: 2,
            worker_id: worker.to_string(),
            plan_id: "plan".to_string(),
            step: 1,
            status: "merged".to_string(),
            final_tier: "routine".to_string(),
            models_used: vec![],
            review_rounds: 1,
            fix_rounds: 0,
            findings: 0,
            findings_high: 0,
            audits: 0,
            cost_micros: 0,
            label: label.map(str::to_string),
            merge_commit: None,
        }
    }

    /// A classifier with one canned answer — enough to drive
    /// [`classify_corpus`], the only networked function under test here.
    struct StubClassifier {
        answer: Option<Answer>,
    }

    #[async_trait]
    impl Classifier for StubClassifier {
        async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
            self.answer.clone()
        }
    }

    /// A classifier that answers every hand-set text with its expected label
    /// (a vague text gets `routine`), at a confidence every swept gate clears
    /// — a perfect Laya, so a test reads the check's arithmetic, not its luck.
    struct HandSetClassifier {
        answers: BTreeMap<String, Answer>,
    }

    impl HandSetClassifier {
        fn new() -> Self {
            let cases = parse_hand_set(HAND_SET_JSONL).expect("the shipped hand set parses");
            let answers = cases
                .into_iter()
                .map(|case| {
                    let label = case
                        .expected
                        .unwrap_or_else(|| route_question::LABEL_ROUTINE.to_string());
                    let answer = Answer::Choice {
                        label,
                        confidence: 0.9,
                        probabilities: BTreeMap::new(),
                    };
                    (case.text, answer)
                })
                .collect();
            Self { answers }
        }
    }

    #[async_trait]
    impl Classifier for HandSetClassifier {
        async fn classify(&self, state: &str, _question: &Question) -> Option<Answer> {
            self.answers.get(state).cloned()
        }
    }

    /// A classifier that never answers, counting how often it was asked.
    struct CountingDeadClassifier {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Classifier for CountingDeadClassifier {
        async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            None
        }
    }

    /// A stored eval record with only its fingerprint set.
    fn stored_record(fingerprint: Option<&str>) -> EvalRecord {
        EvalRecord {
            date: "2026-11-05".to_string(),
            min_confidence_4: None,
            min_confidence_3: None,
            min_confidence_2: None,
            routed_share: None,
            accuracy: None,
            fingerprint: fingerprint.map(str::to_string),
        }
    }

    #[test]
    fn sweep_bounds_and_dates() {
        let gates = sweep_gates();
        assert_eq!(gates.len(), 23);
        assert!((gates[0] - 0.25).abs() < 1e-9);
        assert!((gates[22] - 0.80).abs() < 1e-9);
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(1_700_000_000), "2023-11-14");
        let today = today_utc();
        assert_eq!(today.len(), 10, "got: {today}");
        assert_eq!(today.as_bytes()[4], b'-');
    }

    #[test]
    fn eval_table_picks_the_lowest_threshold_at_90_percent() {
        // Below 0.375 the eight wrong high-confidence answers swamp accuracy;
        // from 0.375 up only correct answers remain, so that is the
        // suggestion — the lowest gate that keeps the 90% floor. The four
        // wrong low-confidence cases never route at any swept gate.
        let mut scores = Vec::new();
        for index in 0..8 {
            scores.push(score(&format!("wrong {index}"), Some("routine"), Some("hard"), 0.35));
        }
        for index in 0..4 {
            scores.push(score(&format!("low {index}"), Some("routine"), Some("hard"), 0.20));
        }
        scores.push(score("right a", Some("routine"), Some("routine"), 0.50));
        scores.push(score("right b", Some("hard"), Some("hard"), 0.60));
        scores.push(score("right c", Some("trivial"), Some("trivial"), 0.70));
        scores.push(score("no answer", Some("trivial"), None, 0.99));

        let table = threshold_table(&scores, three());
        let suggested = suggested_gate(&table).expect("a gate reaches the floor");
        assert!((suggested - 0.375).abs() < 1e-9, "got: {suggested}");

        // Routed counts fall monotonically as the gate rises.
        let mut previous = usize::MAX;
        for row in &table {
            assert!(row.routed <= previous, "{:?}", row);
            previous = row.routed;
        }

        // A corpus no gate can rescue suggests nothing.
        let hopeless: Vec<CaseScore> = (0..4)
            .map(|index| score(&format!("bad {index}"), Some("routine"), Some("hard"), 0.70))
            .collect();
        assert_eq!(suggested_gate(&threshold_table(&hopeless, three())), None);
    }

    #[test]
    fn history_corpus_parses_plan_steps_and_review_tasks() {
        let plan = "# Plan\n\n- [x] 1. Kernel: sessions can skip per-turn routing — Files: src/headless/*. Details: add the flag.\n\n  The spawn struct gains `skip_turn_routing: true` on every Mnemo2 session.\n\n- [ ] 2. **Kernel: the shared routing question** (new module) — one question.\n\n## Acceptance scenarios\n\n- With mode off nothing is classified.\n";
        let review = "## Verdict: PASS\n\n## Tasks\n\n- `alpha` alpha - model glm-5.3, status merged, plan step 1, merge commit `abc123` (3 files, +165 -0)\n\n- `beta` beta - model glm-5.3, status merged, plan step 2, merge commit `def456`\n\n## Findings\n\n- `alpha` / row-style [low] Something (file.rs:51) - fixed\n";

        let steps = plan_step_texts(plan);
        assert_eq!(steps.len(), 2, "got: {steps:?}");
        assert_eq!(
            steps[0],
            "Kernel: sessions can skip per-turn routing — Files: src/headless/*. Details: add the flag. The spawn struct gains skip_turn_routing: true on every Mnemo2 session."
        );
        assert_eq!(steps[1], "Kernel: the shared routing question (new module) — one question.");

        let tasks = review_task_texts(review);
        assert_eq!(tasks, vec!["alpha".to_string(), "beta".to_string()]);

        let corpus = history_corpus(&[plan.to_string()], &[review.to_string()]);
        assert_eq!(corpus.len(), 4);
        assert!(corpus.iter().all(|case| case.expected.is_none()));
    }

    #[test]
    fn hand_set_has_at_least_ten_per_label_and_three_vague() {
        let cases = parse_hand_set(HAND_SET_JSONL).expect("the shipped hand set parses");
        for label in TIERS {
            let count = cases.iter().filter(|case| case.expected.as_deref() == Some(label)).count();
            assert!(count >= 10, "label {label}: {count} cases, need at least 10");
        }
        assert_eq!(cases.iter().filter(|case| case.expected.is_none()).count(), 3);
    }

    #[test]
    fn parse_hand_set_rejects_an_unknown_tier() {
        // Tier ids are not labels: `medium` (the tier `involved` routes to)
        // must be rejected just like an unknown string.
        let error = parse_hand_set("{\"text\": \"x\", \"expected\": \"medium\"}").unwrap_err();
        assert!(error.contains("unknown tier"), "got: {error}");
        let error = parse_hand_set("{\"text\": \"x\"}\nnot json").unwrap_err();
        assert!(error.contains("line 2"), "got: {error}");
    }

    #[test]
    fn outcome_cases_join_route_text_with_labels() {
        // Outcome rows carry tier ids: a legacy `average` converts to `routine`
        // on read, a new-id row maps straight through, and anything that is
        // not a pickable tier (`escalate`, `custom`) is not a case.
        let rows = vec![
            route_row("w1", "Add the log row", None),
            route_row("w2", "Fix the typo", Some("too_short")),
            outcome_row("w1", Some("average")),
            outcome_row("w2", Some("trivial")),
            outcome_row("w3", Some("high")),
            outcome_row("w1", None),
            outcome_row("w4", Some("escalate")),
            outcome_row("w4", Some("custom")),
        ];
        let cases = outcome_cases(&rows);
        assert_eq!(
            cases,
            vec![EvalCase { text: "Add the log row".to_string(), expected: Some("routine".to_string()) }],
            "only a classified route row with a mappable outcome label is a case"
        );
    }

    #[test]
    fn two_label_run_folds_the_missing_rungs() {
        // `routine` and `involved` have no target in the two-label run, so a
        // `hard` answer is the folded expectation — not a miss — while the
        // three-label run counts it wrong.
        let scores = vec![score("add the picker", Some("routine"), Some("hard"), 0.9)];
        let folded = report(&scores, two());
        assert_eq!(folded.labels, 2);
        assert!((folded.default_gate - route_question::default_min_confidence(2)).abs() < 1e-9);
        assert!(folded.table.iter().all(|row| row.accuracy == 1.0));
        let three_labels = report(&scores, three());
        assert!((three_labels.default_gate - route_question::default_min_confidence(3)).abs() < 1e-9);
        assert!((three_labels.row_at(0.75).unwrap().accuracy - 0.0).abs() < 1e-9);
        // The four-label run keeps `routine` offered, so the answer is wrong
        // there too — and it carries its own, lower default gate.
        let four_labels = report(&scores, four());
        assert_eq!(four_labels.labels, 4);
        assert!((four_labels.default_gate - route_question::DEFAULT_MIN_CONFIDENCE_4).abs() < 1e-9);
        assert!((four_labels.row_at(0.75).unwrap().accuracy - 0.0).abs() < 1e-9);
        // An `involved` expectation is itself offered there: a matching answer
        // is right at every gate.
        let scores = vec![score("wire the feature", Some("involved"), Some("involved"), 0.9)];
        let four_labels = report(&scores, four());
        assert!(four_labels.table.iter().all(|row| row.accuracy == 1.0));
    }

    #[test]
    fn report_lists_misses_at_the_default_gate() {
        let scores = vec![
            score("right", Some("routine"), Some("routine"), 0.90),
            score("never routed", Some("trivial"), None, 0.99),
            score("wrong tier", Some("hard"), Some("trivial"), 0.90),
            score("vague routed", None, Some("hard"), 0.90),
            score("vague ignored", None, Some("routine"), 0.10),
        ];
        let report = report(&scores, three());
        let texts: Vec<&str> = report.misses.iter().map(|miss| miss.text.as_str()).collect();
        assert_eq!(texts, vec!["never routed", "wrong tier", "vague routed"]);
        assert_eq!(report.misses[0].got, None);
        assert_eq!(report.misses[1].got.as_deref(), Some("trivial"));
    }

    #[test]
    fn eval_record_uses_the_suggested_gate() {
        let mut scores = Vec::new();
        for index in 0..4 {
            scores.push(score(&format!("right {index}"), Some("routine"), Some("routine"), 0.60));
        }
        for index in 0..4 {
            scores.push(score(&format!("wrong {index}"), Some("routine"), Some("hard"), 0.30));
        }
        let four_labels = report(&scores, four());
        let three_labels = report(&scores, three());
        let two_labels = report(&scores, two());
        let record = eval_record(&four_labels, &three_labels, &two_labels);
        assert_eq!(record.date, today_utc());
        assert_eq!(record.min_confidence_4, four_labels.suggested);
        assert_eq!(record.min_confidence_3, three_labels.suggested);
        assert_eq!(record.min_confidence_2, two_labels.suggested);
        // The share and accuracy are the four-label run's — the question
        // dispatch actually asks.
        let gate = four_labels.suggested.unwrap_or(four_labels.default_gate);
        let row = four_labels.row_at(gate).expect("suggested gate is swept");
        assert_eq!(record.routed_share, Some(row.routed_share));
        assert_eq!(record.accuracy, Some(row.accuracy));
    }

    #[test]
    fn first_prompt_twins_are_plain_language() {
        let cases = vec![EvalCase {
            text: "Add a `routine` model picker to the classifier settings section.".to_string(),
            expected: Some("routine".to_string()),
        }];
        let twins = first_prompt_twins(&cases);
        assert_eq!(
            twins,
            vec![EvalCase {
                text: "Can you Add a routine model picker to the classifier settings section?".to_string(),
                expected: Some("routine".to_string()),
            }]
        );
    }

    #[tokio::test]
    async fn classify_corpus_scores_the_top_probability() {
        // A live-shaped answer: the pick's margin-like `confidence` (0.30)
        // sits below the default gate, the top option's probability (0.9113)
        // above it — the eval scores the latter.
        let answer = Answer::Choice {
            label: "hard".to_string(),
            confidence: 0.30,
            probabilities: BTreeMap::from([
                ("trivial".to_string(), 0.0328),
                ("routine".to_string(), 0.0559),
                ("hard".to_string(), 0.9113),
            ]),
        };
        let stub = StubClassifier { answer: Some(answer) };
        let cases = [EvalCase {
            text: "a subtle race in the dispatch pump".to_string(),
            expected: Some("hard".to_string()),
        }];
        let scores = classify_corpus(&stub, three(), &cases).await;
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].label.as_deref(), Some("hard"));
        assert!((scores[0].confidence.expect("confidence") - 0.9113).abs() < 1e-9);
        assert!(scores[0].routed_at(route_question::DEFAULT_MIN_CONFIDENCE_3));

        // A non-choice answer is still no answer at all.
        let scored = StubClassifier {
            answer: Some(Answer::Score { value: 1.0, confidence: 0.99 }),
        };
        let scores = classify_corpus(&scored, three(), &cases).await;
        assert_eq!(scores[0].label, None);
        assert_eq!(scores[0].confidence, None);
    }

    #[test]
    fn report_with_knn_keeps_the_laya_table_and_attaches_the_overlay() {
        let scores = vec![score("right", Some("routine"), Some("routine"), 0.90)];
        let overlay = KnnEvalReport {
            indexed_rows: 30,
            answered: 1,
            correct: 1,
            accuracy: 1.0,
            laya_routed: 1,
            laya_correct: 1,
            laya_accuracy: 1.0,
            combined_answered: 1,
            combined_correct: 1,
            combined_accuracy: 1.0,
        };
        let with = report_with_knn(&scores, three(), Some(overlay.clone()));
        let without = report(&scores, three());
        assert_eq!(with.table, without.table);
        assert_eq!(with.knn, Some(overlay));
    }

    struct ColdEmbedder;

    #[async_trait]
    impl mnemo::memory::embedder::Embedder for ColdEmbedder {
        async fn embed(&self, _text: &str) -> Vec<f32> {
            vec![0.0; 4]
        }

        fn model_id(&self) -> &str {
            "cold"
        }
    }

    #[tokio::test]
    async fn evaluate_knn_reports_laya_only_when_the_overlay_is_cold() {
        use std::sync::Arc;

        use mnemo::agent::failure_triage_knn::EmbedderGetter;
        use mnemo::agent::route_knn::RouteKnn;
        use mnemo::memory::embedder::Embedder;

        let getter: EmbedderGetter = Arc::new(|| {
            Arc::new(ColdEmbedder) as Arc<dyn Embedder>
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let knn = RouteKnn::new(getter, dir.path().join("missing.jsonl"));
        let cases = vec![EvalCase {
            text: "a routine step".to_string(),
            expected: Some("routine".to_string()),
        }];
        let scores = vec![score("a routine step", Some("routine"), Some("routine"), 0.90)];
        let report = evaluate_knn(&cases, &scores, three(), &knn, 30, 0.80).await;
        assert_eq!(report.indexed_rows, 0);
        assert_eq!(report.answered, 0);
        assert_eq!(report.laya_routed, 1);
        assert_eq!(report.laya_correct, 1);
        assert_eq!(report.combined_answered, 1);
        assert_eq!(report.combined_correct, 1);
        assert!((report.combined_accuracy - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn run_check_reports_progress_and_builds_a_record() {
        let stub = HandSetClassifier::new();
        let progress = std::sync::Mutex::new(Vec::new());
        let on_progress = |done: usize, total: usize| {
            progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((done, total));
        };
        let record = run_check(&stub, &on_progress)
            .await
            .expect("a perfect Laya passes the check");
        let cases = parse_hand_set(HAND_SET_JSONL).expect("the shipped hand set parses");
        let total = 3 * cases.len();
        let progress = progress.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(progress.len(), total);
        assert_eq!(progress.last(), Some(&(total, total)));
        assert_eq!(record.min_confidence_4, Some(0.25));
        assert_eq!(record.routed_share, Some(1.0));
        assert_eq!(record.fingerprint, None);
    }

    #[tokio::test]
    async fn run_check_gives_up_on_a_dead_classifier() {
        let stub = CountingDeadClassifier { calls: AtomicUsize::new(0) };
        let no_progress = |_, _| {};
        let error = run_check(&stub, &no_progress)
            .await
            .expect_err("a dead classifier fails the check");
        assert!(error.contains("stopped answering"), "got: {error}");
        assert_eq!(stub.calls.load(Ordering::SeqCst), DEAD_AFTER_MISSES);
    }

    #[tokio::test]
    async fn run_check_fails_when_most_answers_are_unusable() {
        // A label outside the ladder is no answer at all, and a stub that
        // always answers keeps the dead-classifier guard quiet — the
        // answered-share floor is what fails the run.
        let stub = StubClassifier {
            answer: Some(Answer::Choice {
                label: "bogus".to_string(),
                confidence: 0.9,
                probabilities: BTreeMap::new(),
            }),
        };
        let no_progress = |_, _| {};
        let error = run_check(&stub, &no_progress)
            .await
            .expect_err("an unusable answer set fails the check");
        assert!(error.contains("answered only"), "got: {error}");
    }

    #[test]
    fn needs_check_compares_the_fingerprint() {
        assert!(needs_check(None, "abc"));
        assert!(needs_check(Some(&stored_record(None)), "abc"));
        assert!(needs_check(Some(&stored_record(Some("def"))), "abc"));
        assert!(!needs_check(Some(&stored_record(Some("abc"))), "abc"));
    }

    #[test]
    fn eval_fingerprint_changes_with_the_stamp() {
        let one = eval_fingerprint("checkpoint-a");
        assert_eq!(one, eval_fingerprint("checkpoint-a"));
        assert_ne!(one, eval_fingerprint("checkpoint-b"));
        assert_eq!(one.len(), 64);
        assert!(one.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
    }

    #[test]
    fn apply_suggested_gates_keeps_a_gate_with_no_suggestion() {
        let mut settings = RoutingSettings {
            mode: RoutingMode::Shadow,
            ..RoutingSettings::default()
        };
        let mut record = stored_record(None);
        record.min_confidence_4 = Some(0.5);
        record.min_confidence_2 = Some(0.6);
        apply_suggested_gates(&mut settings, &record);
        assert_eq!(settings.min_confidence_4, 0.5);
        assert_eq!(
            settings.min_confidence_3,
            RoutingSettings::default().min_confidence_3
        );
        assert_eq!(settings.min_confidence_2, 0.6);
        assert_eq!(settings.mode, RoutingMode::Shadow);
        assert_eq!(settings.nudges, RoutingSettings::default().nudges);
    }

    #[test]
    fn check_summary_words_the_shares() {
        let mut record = stored_record(None);
        record.routed_share = Some(0.0169);
        record.accuracy = Some(1.0);
        assert_eq!(
            check_summary(&record),
            "Confident on 2% of test tasks, 100% of those right"
        );
        // A sweep that reached no gate has no shares to word.
        record.routed_share = None;
        assert_eq!(check_summary(&record), "Check finished");
    }

    #[test]
    fn eval_record_round_trips_at_a_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("training").join("route_eval.json");
        let mut record = stored_record(Some("abc"));
        record.min_confidence_4 = Some(0.375);
        record.routed_share = Some(0.5);
        record.accuracy = Some(0.9);
        save_eval_record_at(&path, &record).expect("the record writes");
        assert_eq!(load_eval_record_at(&path), Some(record));
        // A record from before the fingerprint existed parses as none.
        let legacy = r#"{"date": "2026-01-01", "min_confidence_4": 0.4, "routed_share": 0.5, "accuracy": 0.9}"#;
        std::fs::write(&path, legacy).expect("the legacy record writes");
        let loaded = load_eval_record_at(&path).expect("the legacy record parses");
        assert_eq!(loaded.fingerprint, None);
        assert_eq!(loaded.min_confidence_4, Some(0.4));
        assert_eq!(loaded.min_confidence_3, None);
        // A missing file is no record at all.
        assert_eq!(load_eval_record_at(&dir.path().join("missing.json")), None);
    }

    fn reroute_row(worker: &str, to_tier: &str) -> DispatchRoutingRow {
        DispatchRoutingRow::LeadReroute {
            ts: 3,
            worker_id: worker.to_string(),
            plan_id: "plan".to_string(),
            step: 1,
            from_tier: "routine".to_string(),
            to_tier: to_tier.to_string(),
            from_model: None,
            to_model: None,
            status: "working".to_string(),
            review_rounds: 0,
            fix_rounds: 0,
            nudged: false,
        }
    }

    fn override_row(worker: &str, lead_tier: &str) -> DispatchRoutingRow {
        DispatchRoutingRow::LeadOverride {
            ts: 4,
            worker_id: worker.to_string(),
            plan_id: "plan".to_string(),
            step: 1,
            laya_tier: None,
            lead_tier: lead_tier.to_string(),
            requested_tier: None,
            confidence: 0.4,
        }
    }

    fn import_row(text: &str, tier: &str) -> DispatchRoutingRow {
        DispatchRoutingRow::LabelImport {
            ts: 5,
            case_id: String::new(),
            text: text.to_string(),
            tier: tier.to_string(),
            origin: "judged".to_string(),
            judge: Some("opus".to_string()),
            source_ref: "synthetic".to_string(),
        }
    }

    #[test]
    fn proven_cases_take_last_real_label_per_worker() {
        let rows = vec![
            route_row("worker-a", "alpha beta", None),
            outcome_row("worker-a", Some("routine")),
            // A later label for the same worker wins.
            reroute_row("worker-a", "high"),
            // A fix-downshift route row carries the finding text, not the
            // dispatch text: the case keeps the dispatched text.
            route_row(
                "worker-a",
                "a review finding about the merge",
                Some("fix_downshift_selected"),
            ),
        ];
        let cases = proven_cases(&rows);
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].text, "alpha beta");
        assert_eq!(cases[0].text_sha, text_sha256("alpha beta"));
        assert_eq!(cases[0].expected, "high");
    }

    #[test]
    fn proven_cases_ignore_label_imports_and_escalate() {
        let rows = vec![
            // An import is training data, never a case.
            import_row("an imported step text", "high"),
            // A worker whose only label is an escalation has no proven tier.
            route_row("worker-a", "alpha beta", None),
            outcome_row("worker-a", Some("escalate")),
            // A label without a dispatched text is no case either.
            outcome_row("worker-b", Some("routine")),
        ];
        assert!(proven_cases(&rows).is_empty());

        // An escalation row is dropped, so an earlier real label still stands;
        // a `custom` destination is not a tier.
        let rows = vec![
            route_row("worker-c", "gamma delta", None),
            outcome_row("worker-c", Some("routine")),
            outcome_row("worker-c", Some("escalate")),
            reroute_row("worker-c", "custom"),
        ];
        let cases = proven_cases(&rows);
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].expected, "routine");
    }

    #[test]
    fn proven_cases_convert_legacy_ids() {
        let rows = vec![
            route_row("worker-a", "alpha", None),
            outcome_row("worker-a", Some("simple")),
            route_row("worker-b", "beta", None),
            reroute_row("worker-b", "average"),
            route_row("worker-c", "gamma", None),
            outcome_row("worker-c", Some("difficult")),
            route_row("worker-d", "delta", None),
            override_row("worker-d", "medium"),
        ];
        let cases = proven_cases(&rows);
        let expected: BTreeMap<&str, &str> = cases
            .iter()
            .map(|case| (case.text.as_str(), case.expected.as_str()))
            .collect();
        assert_eq!(expected["alpha"], "trivial");
        assert_eq!(expected["beta"], "routine");
        assert_eq!(expected["gamma"], "high");
        assert_eq!(expected["delta"], "medium");
    }

    /// A deterministic token-hash embedder: distinct texts get distinct
    /// vectors, which the zero-vector `ColdEmbedder` cannot do.
    struct TokenEmbedder;

    #[async_trait]
    impl mnemo::memory::embedder::Embedder for TokenEmbedder {
        async fn embed(&self, text: &str) -> Vec<f32> {
            let mut vector = vec![0.0f32; 8];
            let dims = vector.len();
            for word in text.split_whitespace() {
                let hash = word
                    .bytes()
                    .fold(0usize, |hash, byte| hash.wrapping_mul(31) + byte as usize);
                vector[hash % dims] += 1.0;
            }
            vector
        }

        fn model_id(&self) -> &str {
            "token-test"
        }
    }

    /// Write `rows` as log lines.
    fn append_rows(path: &Path, rows: &[DispatchRoutingRow]) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open routing log");
        for row in rows {
            writeln!(file, "{}", serde_json::to_string(row).expect("row serializes"))
                .expect("row");
        }
    }

    #[tokio::test]
    async fn evaluate_proven_excludes_the_case_itself() {
        use std::sync::Arc;

        use mnemo::agent::failure_triage_knn::EmbedderGetter;
        use mnemo::agent::route_knn::RouteKnn;
        use mnemo::memory::embedder::Embedder;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        // Exactly one entry per distinct text: a case's only neighbour would be
        // itself, which the leave-one-out query must exclude.
        let rows = vec![
            route_row("worker-a", "alpha beta gamma", None),
            outcome_row("worker-a", Some("routine")),
        ];
        append_rows(&path, &rows);
        let getter: EmbedderGetter = Arc::new(|| Arc::new(TokenEmbedder) as Arc<dyn Embedder>);
        let knn = RouteKnn::new(getter, path);
        let cases = proven_cases(&rows);
        assert_eq!(cases.len(), 1);
        let stub = StubClassifier {
            answer: Some(Answer::Choice {
                label: "routine".to_string(),
                confidence: 0.9,
                probabilities: BTreeMap::new(),
            }),
        };
        let report = evaluate_proven(&cases, &stub, &knn, four(), 1).await;
        assert_eq!(report.cases, 1);
        assert_eq!(report.skipped, 0);
        assert_eq!(report.by_expected.get("routine"), Some(&1));
        // The overlay is warm — its one entry is indexed — so an empty sweep is
        // the leave-one-out exclusion at work, not a cold index.
        assert_eq!(knn.indexed_rows().await, 1);
        for row in &report.knn_sweep {
            assert_eq!(row.answered, 0, "share {} answered itself", row.min_share);
            assert_eq!(row.correct, 0);
        }
        assert_eq!(report.knn_imported_vote_share, 0.0);
        // Without the exclusion the very same query answers — the exclusion is
        // what removed the vote.
        assert!(knn.classify(&cases[0].text, four(), 1).await.is_some());
        // Laya still answers, so the combined policy keeps its case.
        assert_eq!(report.laya.answered, 1);
        assert_eq!(report.laya.correct, 1);
        assert!((report.laya.exact - 1.0).abs() < 1e-9);
        assert_eq!(report.laya_gated.answered, 1);
        assert_eq!(report.combined_at_default_share.answered, 1);
        assert_eq!(report.combined_at_default_share.correct, 1);
        assert_eq!(
            report
                .confusion_laya
                .get(&("routine".to_string(), "routine".to_string())),
            Some(&1)
        );
        assert_eq!(report.laya_answer_histogram.get("routine"), Some(&1));
        // `--json` prints the report, so it must serialize: the confusion map
        // keys on a PAIR, which a JSON object cannot, so it emits a list.
        let json = serde_json::to_value(&report).expect("the report serializes");
        assert!(json
            .get("confusion_laya")
            .is_some_and(|rows| rows.as_array().is_some_and(|rows| rows.len() == 1)));
    }
}

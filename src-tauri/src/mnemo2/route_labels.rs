// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Label candidates travel out to a judge and imported labels come back in
//! (plan d4d7605c, step 3).
//!
//! The kNN overlay only learns from rows of
//! `~/.mnemo/laya/training/dispatch_routing.jsonl`, and the Laya model never
//! fine-tunes (0.3.20 has no such surface), so the corpus grows two ways beside
//! real outcomes: a strong model judging step texts that carry no outcome
//! (origin `judged`) and made-up specs for the thin tiers (origin `synthetic`).
//! This module is both ends of that pipeline and nothing else — the judging
//! itself is a Claude Code agent reading an exported file, never new
//! LLM-calling code.
//!
//! - [`candidates`] picks the step texts the log has no real label for — a
//!   `route` row's classified text (as `route:<worker_id>`) and every step of a
//!   plan document (as `plan:<plan_id>#<step>`, the only source ref that
//!   travels with a repository, see
//!   [`laya_learnings`](super::laya_learnings)) — so the judge sees text, not a
//!   worker id or a plan line number.
//! - [`validate_imports`] turns a judged file into `label_import` rows: the
//!   case id is recomputed from the text, the tier must be on the pickable
//!   ladder, and one bad line never aborts the file.
//! - [`append_imports`] appends those rows through the log writer's own
//!   appender and reports how many of them it found in the file afterwards.
//!
//! Imported labels are training data, never evidence: the overlay weighs them
//! at half a real label's vote and the eval never scores them (plan d4d7605c).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use mnemo::config::endpoints::TierLadder;

use super::dispatch_routing::{text_sha256, DispatchRoutingRow};
use super::route_eval;

/// The pickable rungs of the tier ladder, cheapest first — the only tiers a
/// label may name. `escalate` is never a first pick and `custom` is not a
/// rung, so both are rejected on import (design §3.1).
pub const TIERS: [&str; 4] = ["trivial", "routine", "medium", "high"];

/// The shortest step text worth judging: below this a text is a fragment the
/// tier ladder cannot separate (a bare file name, a one-line heading).
pub const MIN_CANDIDATE_CHARS: usize = 40;

/// How many candidates an export writes unless the caller sets another limit:
/// a batch a judge can read in one session, with the true total printed beside
/// it so nothing is silently dropped.
pub const CANDIDATE_CAP: usize = 2000;

/// One unlabelled step text handed to a judge, as one JSON object per line.
///
/// A judged line round-trips: [`ImportLine`] reads `text`, `tier` and
/// `source_ref` and ignores the rest, so a judge can copy the exported object
/// and add a `tier` (`exported_candidate_lines_round_trip_through_import`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    /// Hex SHA-256 of `text` — the case id the imported label will carry, and
    /// the id that keeps a text from being judged twice.
    pub case_id: String,
    /// The step text itself.
    pub text: String,
    /// Where the text came from: `route:<worker_id>` for a classified dispatch
    /// or `plan:<plan_id>#<step>` (1-based) for a plan step.
    pub source_ref: String,
}

/// One line of a label file: the text a judge read, the tier it chose and,
/// optionally, the source ref it copied from the exported candidate.
#[derive(Clone, Debug, Deserialize)]
pub struct ImportLine {
    /// The judged step text.
    pub text: String,
    /// The tier the judge named, as a ladder id (legacy ids are converted).
    pub tier: String,
    /// The original `route:<worker_id>` / `plan:<plan_id>#<step>` ref, so a
    /// plan-sourced label keeps travelling with its project. A synthetic line
    /// has none and gets `synthetic`.
    #[serde(default)]
    pub source_ref: Option<String>,
}

/// Where an imported label came from: [`Origin::Judged`] (a strong model read
/// the text) or [`Origin::Synthetic`] (a made-up spec for a thin tier).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A strong model judged an exported step text.
    Judged,
    /// A hand-written or generated spec for a thin tier.
    Synthetic,
}

impl Origin {
    /// The `origin` field a `label_import` row stores.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Judged => "judged",
            Self::Synthetic => "synthetic",
        }
    }

    /// Parse the CLI's `--origin` value; anything else is a usage error.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "judged" => Some(Self::Judged),
            "synthetic" => Some(Self::Synthetic),
            _ => None,
        }
    }
}

/// What [`validate_imports`] made of a label file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportPlan {
    /// The `label_import` rows to append, in file order.
    pub rows: Vec<DispatchRoutingRow>,
    /// `tier` → how many accepted rows carry it.
    pub per_tier: BTreeMap<String, usize>,
    /// Every skipped line: its 1-based line number and why it was rejected.
    /// A rejected line never aborts the file.
    pub rejected: Vec<(usize, String)>,
}

/// Real and imported labels per tier — the corpus the kNN overlay votes over.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LabelStats {
    /// `tier` → how many workers carry that real label (one label per worker,
    /// the later row winning, as the overlay votes).
    pub real: BTreeMap<String, usize>,
    /// `tier` → how many imported cases the overlay would index at that tier
    /// (one per text, the later row winning, and none for a text a real label
    /// owns).
    pub imported: BTreeMap<String, usize>,
}

/// The unlabelled step texts worth judging, in a deterministic order: the
/// log's classified dispatch texts in log order, then every step of
/// `plan_markdowns` (`plan_id`, document) sorted by plan id.
///
/// A text is picked only when no real label owns it and no import names it
/// already, when it is at least [`MIN_CANDIDATE_CHARS`] long, and only its
/// first occurrence (the case id is the text's sha, so the same text exported
/// twice would be judged twice). `limit` truncates the result; the caller that
/// reports a total must call without it.
pub fn candidates(
    rows: &[DispatchRoutingRow],
    plan_markdowns: &[(String, String)],
    limit: Option<usize>,
) -> Vec<Candidate> {
    let labelled = real_labels(rows);
    let mut taken: BTreeSet<String> = imported_shas(rows);
    taken.extend(owned_text_shas(rows));
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut picked: Vec<Candidate> = Vec::new();

    for row in rows {
        // Only a classified dispatch (`skip` absent) carries the text the
        // worker was dispatched with; a skipped row's text is the reason, not
        // a step.
        let DispatchRoutingRow::Route { worker_id, text, skip: None, .. } = row else {
            continue;
        };
        if labelled.contains_key(worker_id) || !long_enough(text) {
            continue;
        }
        let case_id = text_sha256(text);
        if taken.contains(&case_id) || !seen.insert(case_id.clone()) {
            continue;
        }
        picked.push(Candidate {
            case_id,
            text: text.clone(),
            source_ref: format!("route:{worker_id}"),
        });
    }

    let mut plans: Vec<&(String, String)> = plan_markdowns.iter().collect();
    plans.sort_by(|left, right| left.0.cmp(&right.0));
    for (plan_id, markdown) in plans {
        for (index, step) in route_eval::plan_step_texts(markdown).iter().enumerate() {
            if !long_enough(step) {
                continue;
            }
            let case_id = text_sha256(step);
            if taken.contains(&case_id) || !seen.insert(case_id.clone()) {
                continue;
            }
            picked.push(Candidate {
                case_id,
                text: step.clone(),
                source_ref: format!("plan:{plan_id}#{}", index + 1),
            });
        }
    }

    if let Some(limit) = limit {
        picked.truncate(limit);
    }
    picked
}

/// Validate a label file into `label_import` rows: one row per accepted line,
/// in file order, with the case id recomputed from the text and `ts` stamped
/// as `now_ms`.
///
/// A line is rejected — never aborting the file — when it is not JSON, when its
/// text is empty, when its tier is `escalate`, `custom` or unknown (legacy ids
/// are converted first), when it is judged but names no source ref, and when
/// the text already carries a real label in `existing`.
pub fn validate_imports(
    lines: &str,
    origin: Origin,
    judge: &str,
    existing: &[DispatchRoutingRow],
    now_ms: u64,
) -> ImportPlan {
    let owned = owned_text_shas(existing);
    let mut plan = ImportPlan::default();
    // A file written by a Windows tool (PowerShell, Notepad) may open with a
    // UTF-8 BOM; without this the first judged line would be rejected as
    // malformed JSON for an invisible reason.
    let lines = lines.strip_prefix('\u{feff}').unwrap_or(lines);
    for (index, line) in lines.lines().enumerate() {
        let number = index + 1;
        if line.trim().is_empty() {
            continue;
        }
        let line: ImportLine = match serde_json::from_str(line) {
            Ok(line) => line,
            Err(error) => {
                plan.rejected.push((number, format!("malformed JSON: {error}")));
                continue;
            }
        };
        if line.text.trim().is_empty() {
            plan.rejected.push((number, "empty text".to_string()));
            continue;
        }
        // Legacy ids (`simple`, `average`, `difficult`) are converted on the
        // way in, exactly as the overlay converts them on the way out.
        let named = TierLadder::convert_old_id(&line.tier).unwrap_or(line.tier.as_str());
        let Some(tier) = TIERS.iter().copied().find(|candidate| *candidate == named) else {
            let reason = match named {
                "escalate" => "escalate is never a training label".to_string(),
                "custom" => "custom is not a ladder tier".to_string(),
                other => format!("unknown tier '{other}'"),
            };
            plan.rejected.push((number, reason));
            continue;
        };
        let source_ref = match line
            .source_ref
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(source_ref) => source_ref.to_string(),
            None => match origin {
                Origin::Synthetic => "synthetic".to_string(),
                Origin::Judged => {
                    plan.rejected.push((
                        number,
                        "missing source_ref: a judged label must say where the text \
                         came from (route:<worker_id> or plan:<plan_id>#<step>)"
                            .to_string(),
                    ));
                    continue;
                }
            },
        };
        let case_id = text_sha256(&line.text);
        if owned.contains(&case_id) {
            plan.rejected
                .push((number, "real label exists for this text".to_string()));
            continue;
        }
        *plan.per_tier.entry(tier.to_string()).or_insert(0) += 1;
        plan.rows.push(DispatchRoutingRow::LabelImport {
            ts: now_ms,
            case_id,
            text: line.text,
            tier: tier.to_string(),
            origin: origin.as_str().to_string(),
            judge: Some(judge.trim().to_string()).filter(|name| !name.is_empty()),
            source_ref,
        });
    }
    plan
}

/// Append `rows` to the routing log through the log writer's own appender
/// ([`mnemo::model_routing::append_row`]) and report how many of them the file
/// contains afterwards.
///
/// The appender is best-effort by design — training data must never fail a
/// turn — so it reports no error of its own. A caller that has to know whether
/// the write landed (the import CLI, whose dry run promises nothing was
/// written) therefore counts each row's serialized line before and after and
/// returns the number it actually found: a partial append on a full disk
/// returns a count below `rows.len()` rather than an error, and only an
/// unreadable log is an error.
pub fn append_imports(log: &Path, rows: &[DispatchRoutingRow]) -> Result<usize, String> {
    if rows.is_empty() {
        return Ok(0);
    }
    let before = line_counts(log)?;
    for row in rows {
        mnemo::model_routing::append_row(log, row);
    }
    let after = line_counts(log)?;
    let mut added: BTreeMap<String, usize> = BTreeMap::new();
    for (line, count) in &after {
        let before_count = before.get(line).copied().unwrap_or(0);
        if *count > before_count {
            added.insert(line.clone(), count - before_count);
        }
    }
    let mut verified = 0usize;
    for row in rows {
        let Ok(line) = serde_json::to_string(row) else {
            continue;
        };
        if let Some(remaining) = added.get_mut(&line) {
            if *remaining > 0 {
                *remaining -= 1;
                verified += 1;
            }
        }
    }
    Ok(verified)
}

/// Real and imported labels per tier, counted the way the overlay votes: one
/// real label per worker (the later row winning, only for a worker whose route
/// text the log still carries) and one imported label per text (the later row
/// winning, never for a text a real label owns).
pub fn label_stats(rows: &[DispatchRoutingRow]) -> LabelStats {
    let texts = route_texts(rows);
    let mut stats = LabelStats::default();
    for (worker, tier) in real_labels(rows) {
        if texts.contains_key(worker.as_str()) {
            *stats.real.entry(tier).or_insert(0) += 1;
        }
    }
    let owned = owned_text_shas(rows);
    let mut cases: BTreeMap<String, String> = BTreeMap::new();
    for row in rows {
        let DispatchRoutingRow::LabelImport { text, tier, .. } = row else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let Some(tier) = pickable_tier(tier) else {
            continue;
        };
        let case_id = text_sha256(text);
        if owned.contains(&case_id) {
            cases.remove(&case_id);
            continue;
        }
        cases.insert(case_id, tier.to_string());
    }
    for tier in cases.values() {
        *stats.imported.entry(tier.clone()).or_insert(0) += 1;
    }
    stats
}

/// The routing log's rows in log order. A missing log is no rows, and a torn or
/// unparsable line is skipped — the log is append-only and never rewritten.
pub fn load_rows(log: &Path) -> Vec<DispatchRoutingRow> {
    let Ok(text) = std::fs::read_to_string(log) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Whether a text is long enough to be worth judging.
fn long_enough(text: &str) -> bool {
    text.trim().chars().count() >= MIN_CANDIDATE_CHARS
}

/// The ladder tier `tier` names: a legacy id converted, `escalate`, `custom`
/// and unknown ids refused.
fn pickable_tier(tier: &str) -> Option<&'static str> {
    let tier = TierLadder::convert_old_id(tier).unwrap_or(tier);
    TIERS.iter().copied().find(|candidate| *candidate == tier)
}

/// The tier a row really labels, if any: an `outcome`'s derived label, a
/// reroute's destination, or a lead override's tier — the rows the kNN overlay
/// counts as real labels, so "already labelled" here means exactly what the
/// overlay indexes.
fn real_label_tier(row: &DispatchRoutingRow) -> Option<&str> {
    let tier = match row {
        DispatchRoutingRow::Outcome { label: Some(label), .. } => label.as_str(),
        DispatchRoutingRow::LeadReroute { to_tier, .. }
        | DispatchRoutingRow::UserReroute { to_tier, .. } => to_tier.as_str(),
        DispatchRoutingRow::LeadOverride { lead_tier, .. } => lead_tier.as_str(),
        _ => return None,
    };
    pickable_tier(tier)
}

/// The worker a real-label row names.
fn labelled_worker(row: &DispatchRoutingRow) -> Option<&str> {
    match row {
        DispatchRoutingRow::Outcome { worker_id, .. }
        | DispatchRoutingRow::LeadReroute { worker_id, .. }
        | DispatchRoutingRow::UserReroute { worker_id, .. }
        | DispatchRoutingRow::LeadOverride { worker_id, .. } => Some(worker_id),
        _ => None,
    }
}

/// `worker_id` → its real ladder tier, a later row superseding an earlier one
/// (one label per worker, as the overlay votes).
fn real_labels(rows: &[DispatchRoutingRow]) -> BTreeMap<String, String> {
    let mut labels: BTreeMap<String, String> = BTreeMap::new();
    for row in rows {
        let (Some(tier), Some(worker)) = (real_label_tier(row), labelled_worker(row)) else {
            continue;
        };
        labels.insert(worker.to_string(), tier.to_string());
    }
    labels
}

/// `worker_id` → the text the worker was dispatched with: the last `route` row
/// that is a dispatch. A fix-downshift route row reuses the worker id for a
/// review finding, so it is not the worker's step text — the same rule the
/// overlay applies when it joins a label to its text.
fn route_texts(rows: &[DispatchRoutingRow]) -> BTreeMap<&str, &str> {
    let mut texts: BTreeMap<&str, &str> = BTreeMap::new();
    for row in rows {
        let DispatchRoutingRow::Route { worker_id, text, skip, .. } = row else {
            continue;
        };
        if skip
            .as_deref()
            .is_some_and(|skip| skip.starts_with("fix_downshift"))
        {
            continue;
        }
        if text.trim().is_empty() {
            continue;
        }
        texts.insert(worker_id.as_str(), text.as_str());
    }
    texts
}

/// `sha256(text)` of every text a real label owns — the texts an imported label
/// must never vote for (plan d4d7605c, decision 3).
fn owned_text_shas(rows: &[DispatchRoutingRow]) -> BTreeSet<String> {
    let texts = route_texts(rows);
    real_labels(rows)
        .keys()
        .filter_map(|worker| texts.get(worker.as_str()).map(|text| text_sha256(text)))
        .collect()
}

/// `sha256(text)` of every text an imported label already names, recomputed
/// from the text — a row's stored `case_id` is never trusted.
fn imported_shas(rows: &[DispatchRoutingRow]) -> BTreeSet<String> {
    rows.iter()
        .filter_map(|row| match row {
            DispatchRoutingRow::LabelImport { text, .. } if !text.trim().is_empty() => {
                Some(text_sha256(text))
            }
            _ => None,
        })
        .collect()
}

/// How often each non-empty line occurs in `path`; a missing file has no lines.
fn line_counts(path: &Path) -> Result<BTreeMap<String, usize>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        *counts.entry(line.to_string()).or_insert(0) += 1;
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mnemo2::dispatch_routing::RoutingMode;

    /// A dispatch text of 90 characters — over [`MIN_CANDIDATE_CHARS`].
    const STEP_A: &str =
        "Route the imported label through the log writer and report the rows found on disk";
    /// A second dispatch text, distinct from [`STEP_A`].
    const STEP_B: &str =
        "Print the per-tier counts of real and imported routing labels for the overlay";

    /// A throwaway temp dir, never the real training log: `CARGO_TARGET_TMPDIR`
    /// is only set for integration tests and benches, not for a library's own
    /// unit tests.
    fn temp_dir() -> tempfile::TempDir {
        tempfile::TempDir::new().expect("a throwaway temp dir")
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
            text_sha256: text_sha256(text),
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

    fn import_row(text: &str, tier: &str) -> DispatchRoutingRow {
        DispatchRoutingRow::LabelImport {
            ts: 3,
            case_id: text_sha256(text),
            text: text.to_string(),
            tier: tier.to_string(),
            origin: "judged".to_string(),
            judge: Some("opus".to_string()),
            source_ref: format!("route:{}", text_sha256(text)),
        }
    }

    /// A one-step plan document whose step text is `step` — the shape
    /// `route_eval::plan_step_texts` reads back unchanged.
    fn plan_document(step: &str) -> String {
        format!("# A plan\n\n- [ ] 1. {step}\n")
    }

    #[test]
    fn candidates_skip_really_labelled_and_imported_texts() {
        let rows = vec![
            route_row("w1", STEP_A, None),
            outcome_row("w1", Some("routine")),
            route_row("w2", STEP_B, None),
            import_row("A text the judge already labelled for another case entirely", "high"),
        ];
        let plans = vec![("aaaa".to_string(), plan_document(STEP_A))];

        let picked = candidates(&rows, &plans, None);
        let refs: Vec<&str> = picked.iter().map(|candidate| candidate.source_ref.as_str()).collect();
        assert_eq!(refs, vec!["route:w2"], "only the unlabelled, unimported text is a candidate");

        // The really-labelled text is skipped even when a plan names it, and
        // the already-imported text is skipped too.
        assert!(picked.iter().all(|candidate| candidate.case_id != text_sha256(STEP_A)));
        assert!(picked.iter().all(|candidate| candidate.case_id
            != text_sha256("A text the judge already labelled for another case entirely")));
    }

    #[test]
    fn candidates_dedup_and_drop_short_texts() {
        let rows = vec![
            route_row("w1", STEP_A, None),
            route_row("w2", STEP_A, None),
            route_row("w3", "a short step", None),
            route_row("w4", STEP_B, Some("too_short")),
        ];
        let plans = vec![
            ("bbbb".to_string(), plan_document(STEP_A)),
            ("aaaa".to_string(), plan_document(STEP_B)),
            ("cccc".to_string(), plan_document("tiny")),
        ];

        let picked = candidates(&rows, &plans, None);
        let refs: Vec<&str> = picked.iter().map(|candidate| candidate.source_ref.as_str()).collect();
        assert_eq!(
            refs,
            vec!["route:w1", "plan:aaaa#1"],
            "one candidate per text: the first route row wins, a skipped row and a short text are dropped, plans come sorted by id"
        );

        // A limit truncates the same deterministic order.
        let limited = candidates(&rows, &plans, Some(1));
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].source_ref, "route:w1");
    }

    #[test]
    fn validate_rejects_escalate_custom_and_bad_json_per_line() {
        let file = format!(
            "{{\"text\":{step:?},\"tier\":\"routine\",\"source_ref\":\"route:w1\"}}\n\
             {{\"text\":\"a text that names the escalation rung\",\"tier\":\"escalate\"}}\n\
             {{\"text\":\"a text that names the custom rung\",\"tier\":\"custom\"}}\n\
             {{this is not json}}\n\
             \n\
             {{\"text\":\"a text with an invented tier name\",\"tier\":\"gigantic\",\"source_ref\":\"synthetic\"}}\n",
            step = STEP_B
        );

        let plan = validate_imports(&file, Origin::Judged, "opus", &[], 7);
        assert_eq!(plan.rows.len(), 1, "the one good line still imports");
        assert_eq!(plan.per_tier.get("routine"), Some(&1));
        let reasons: Vec<(usize, &str)> = plan
            .rejected
            .iter()
            .map(|(line, reason)| (*line, reason.as_str()))
            .collect();
        assert_eq!(reasons.len(), 4);
        assert_eq!(reasons[0].0, 2);
        assert!(reasons[0].1.contains("escalate"), "got {}", reasons[0].1);
        assert_eq!(reasons[1].0, 3);
        assert!(reasons[1].1.contains("custom"), "got {}", reasons[1].1);
        assert_eq!(reasons[2].0, 4);
        assert!(reasons[2].1.contains("malformed JSON"), "got {}", reasons[2].1);
        assert_eq!(reasons[3].0, 6, "the blank line is skipped, not rejected");
        assert!(reasons[3].1.contains("gigantic"), "got {}", reasons[3].1);
    }

    #[test]
    fn validate_recomputes_case_id_from_text() {
        // A doctored case id and a legacy tier id: the row must carry the
        // text's own sha and the converted tier.
        let file = format!(
            "{{\"text\":{step:?},\"tier\":\"average\",\"case_id\":\"deadbeef\",\"source_ref\":\"plan:aaaa#2\"}}\n",
            step = STEP_A
        );
        let plan = validate_imports(&file, Origin::Judged, "opus", &[], 11);
        assert!(plan.rejected.is_empty(), "got {:?}", plan.rejected);
        assert_eq!(plan.rows.len(), 1);
        let DispatchRoutingRow::LabelImport { case_id, tier, origin, judge, source_ref, ts, text } =
            &plan.rows[0]
        else {
            panic!("an import is a label_import row");
        };
        assert_eq!(case_id, &text_sha256(STEP_A));
        assert_ne!(case_id, "deadbeef");
        assert_eq!(tier, "routine", "the legacy id is converted");
        assert_eq!(text, STEP_A);
        assert_eq!(origin, "judged");
        assert_eq!(judge.as_deref(), Some("opus"));
        assert_eq!(source_ref, "plan:aaaa#2");
        assert_eq!(*ts, 11);
        assert_eq!(plan.per_tier.get("routine"), Some(&1));
    }

    #[test]
    fn validate_rejects_text_with_real_label() {
        let rows = vec![route_row("w1", STEP_A, None), outcome_row("w1", Some("routine"))];
        let file = format!(
            "{{\"text\":{step:?},\"tier\":\"high\",\"source_ref\":\"route:w1\"}}\n",
            step = STEP_A
        );
        let plan = validate_imports(&file, Origin::Judged, "opus", &rows, 5);
        assert!(plan.rows.is_empty(), "a really-labelled text never takes an import");
        assert_eq!(plan.rejected.len(), 1);
        assert_eq!(plan.rejected[0].0, 1);
        assert!(plan.rejected[0].1.contains("real label"), "got {}", plan.rejected[0].1);
        assert!(plan.per_tier.is_empty());
    }

    #[test]
    fn append_imports_writes_label_import_rows() {
        let dir = temp_dir();
        let log = dir.path().join("laya").join("dispatch_routing.jsonl");

        let file = format!(
            "{{\"text\":{first:?},\"tier\":\"routine\",\"source_ref\":\"route:w1\"}}\n\
             {{\"text\":{second:?},\"tier\":\"high\",\"source_ref\":\"plan:aaaa#1\"}}\n",
            first = STEP_A,
            second = STEP_B
        );
        let plan = validate_imports(&file, Origin::Judged, "opus", &[], 17);
        assert_eq!(plan.rows.len(), 2);
        assert_eq!(append_imports(&log, &plan.rows), Ok(2), "both rows reach the log");

        let written = load_rows(&log);
        assert_eq!(written.len(), 2);
        let tiers: Vec<String> = written
            .iter()
            .map(|row| match row {
                DispatchRoutingRow::LabelImport { tier, .. } => tier.clone(),
                _ => panic!("only label_import rows were appended"),
            })
            .collect();
        assert_eq!(tiers, vec!["routine", "high"]);

        // A second append adds its own row beside the first two.
        assert_eq!(append_imports(&log, &plan.rows[..1]), Ok(1));
        assert_eq!(load_rows(&log).len(), 3);
    }

    /// The regression test for the export→judge→import round trip: every line
    /// [`candidates`] writes survives [`validate_imports`] after a judge adds
    /// only a `tier`, with the same case id and the same source ref — so a
    /// judged file never comes back with rejects it cannot explain.
    #[test]
    fn exported_candidate_lines_round_trip_through_import() {
        let rows = vec![route_row("w1", STEP_A, None)];
        let plans = vec![("aaaa".to_string(), plan_document(STEP_B))];
        let picked = candidates(&rows, &plans, None);
        let refs: Vec<&str> = picked.iter().map(|candidate| candidate.source_ref.as_str()).collect();
        assert_eq!(refs, vec!["route:w1", "plan:aaaa#1"]);

        let judged: Vec<String> = picked
            .iter()
            .map(|candidate| {
                let mut value =
                    serde_json::to_value(candidate).expect("a candidate is serializable");
                value["tier"] = serde_json::Value::String("medium".to_string());
                serde_json::to_string(&value).expect("a judged line is serializable")
            })
            .collect();
        // The judge's file is what a Windows tool wrote: a UTF-8 BOM must not
        // turn its first line into a malformed-JSON reject.
        let file = format!("\u{feff}{}", judged.join("\n"));

        let plan = validate_imports(&file, Origin::Judged, "opus", &rows, 23);
        assert!(
            plan.rejected.is_empty(),
            "every exported line round-trips, got {:?}",
            plan.rejected
        );
        assert_eq!(plan.rows.len(), picked.len());
        for (row, candidate) in plan.rows.iter().zip(&picked) {
            let DispatchRoutingRow::LabelImport { case_id, source_ref, tier, .. } = row else {
                panic!("an import is a label_import row");
            };
            assert_eq!(case_id, &candidate.case_id);
            assert_eq!(source_ref, &candidate.source_ref);
            assert_eq!(tier, "medium");
        }
    }
}

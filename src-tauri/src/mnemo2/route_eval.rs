// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The routing eval's core: the dispatch log's labelled and proven cases,
//! and the proven-tier report the `mnemo2-app` package's
//! `mnemo2_route_eval` example prints — the kNN routing hint scored
//! leave-one-out and the lead's own recorded tier, both against the tiers
//! the log proves (plan d834ee41). Everything here is pure or reads only the
//! `RouteKnn` it is handed, so no test touches the network or `~/.mnemo`.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use mnemo::RouteKnn;
use mnemo::{route_question, text_sha256, OfferedLabels};
use mnemo::config::endpoints::{TierLadder, TIER_IDS};

use super::dispatch_routing::{DispatchRoutingRow, RoutingSettings};

/// One labelled case mined from the dispatch log: the routed text and the tier
/// label it earned.
#[derive(Clone, Debug, PartialEq)]
pub struct EvalCase {
    /// The step-spec / first-prompt text the routing hint sees.
    pub text: String,
    /// The tier a correct answer names; `None` means the case carries no proven
    /// tier (a mined step the log does not label).
    pub expected: Option<String>,
}

/// Strip the markdown emphasis a plan/review line carries (`**` and
/// backticks) and collapse whitespace — the text the routing hint reads should
/// be the prose, not the formatting. A single `*` survives because plan steps
/// carry globs (`src/headless/*`).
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
/// stripped. This is the text `team_dispatch` logs for the routing hint.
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

/// The cases the dispatch log already labels: a worker's routed text joined
/// to its derived outcome label (design §4.8). The log does not record which
/// labels were weak, so every labelled outcome is mined. Outcome rows carry
/// tier ids — legacy ones (`simple` / `average` / `difficult`) are converted
/// on read — mapped onto the routing labels ([`logged_tier_label`]); anything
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

/// The routing label for a tier id stored in a log row, converting legacy ids on
/// the way (`simple` → `trivial`, `average` → `routine`, `difficult` →
/// `high`); `None` for anything that is not a pickable tier — `escalate` (an
/// escalation is never a training label), `custom`, and unknown strings. The
/// two sanctioned mappings composed ([`TierLadder::convert_old_id`] then
/// [`route_question::label_for_tier`]): nothing maps around them.
pub fn logged_tier_label(tier: &str) -> Option<&'static str> {
    let converted = TierLadder::convert_old_id(tier).unwrap_or(tier);
    route_question::label_for_tier(converted)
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

/// The label a kNN tier vote names, for comparison with a case's expected
/// label. Votes carry ladder tier ids ([`RouteKnnVote::tier`]), already
/// converted from legacy ids when the row was indexed, so this is a straight
/// delegation to the kernel's only label↔tier mapping.
fn label_for_tier(tier: &str) -> Option<&'static str> {
    route_question::label_for_tier(tier)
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
    /// The tier the lead passed for this worker (its kept route row's
    /// `lead_tier`, legacy ids converted); `None` when the lead passed
    /// `auto`, named no pickable tier, or the row predates the field.
    pub lead_tier: Option<String>,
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
/// excludes exactly the entry that worker's real label sits on. The route row
/// also carries the tier the lead picked, which the report scores separately.
pub fn proven_cases(rows: &[DispatchRoutingRow]) -> Vec<ProvenCase> {
    let mut texts: BTreeMap<&str, (&str, Option<&str>)> = BTreeMap::new();
    for row in rows {
        let DispatchRoutingRow::Route { worker_id, text, skip, lead_tier, .. } = row else {
            continue;
        };
        if skip
            .as_deref()
            .is_some_and(|skip| skip.starts_with("fix_downshift"))
            || text.trim().is_empty()
        {
            continue;
        }
        texts.insert(worker_id.as_str(), (text.as_str(), lead_tier.as_deref()));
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
        .filter_map(|(worker, (text, lead))| {
            Some(ProvenCase {
                text: text.to_string(),
                text_sha: text_sha256(text),
                expected: labels.get(worker)?.to_string(),
                lead_tier: lead.and_then(proven_tier).map(str::to_string),
            })
        })
        .collect()
}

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

/// The honest tier report: how often the overlay's leave-one-out vote names the
/// proven tier, and how often the lead's own recorded tier does — the two
/// policies a dispatch actually runs on. Imported `label_import` rows never
/// appear here — they are training data, not proof — so every number measures
/// exactly what real work proved.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProvenReport {
    /// Cases scored (a case whose text is empty is skipped, see `skipped`).
    pub cases: usize,
    /// Cases skipped because their text is empty.
    pub skipped: usize,
    /// How many cases each proven tier has: `trivial`..`high`.
    pub by_expected: BTreeMap<String, usize>,
    /// The overlay's leave-one-out coverage and exact count at each swept `min_share`.
    pub knn_sweep: Vec<KnnSweepRow>,
    /// The overlay at the shipped default `knn_min_share` (the share a hint needs).
    pub knn_at_default_share: TierScore,
    /// The lead's own recorded tier, on every case that has one.
    pub lead: TierScore,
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

/// Score the kNN routing hint and the lead's own tier on the log's proven
/// tiers, with every case excluded from its own vote.
///
/// Each case is one `classify_excluding` query over the log: at least
/// `min_rows` real labels must exist before any vote is cast, and a vote
/// counts once its share clears the shipped `knn_min_share` (the sweep shows
/// every other share). The lead's tier — the one its route row recorded — is
/// scored the same exact / within-one way, and a case with no lead tier is
/// simply not answered by it. Imported `label_import` rows never reach here.
pub async fn evaluate_proven(
    cases: &[ProvenCase],
    knn: &RouteKnn,
    offered: OfferedLabels,
    min_rows: usize,
) -> ProvenReport {
    let default_share = RoutingSettings::default().knn_min_share;
    let scored: Vec<&ProvenCase> = cases.iter().filter(|case| !case.text.trim().is_empty()).collect();
    let skipped = cases.len() - scored.len();
    let mut by_expected: BTreeMap<String, usize> = BTreeMap::new();
    let (mut knn_answered, mut knn_correct, mut knn_within) = (0, 0, 0);
    let (mut lead_answered, mut lead_correct, mut lead_within) = (0, 0, 0);
    let mut sweep: Vec<KnnSweepRow> = PROVEN_MIN_SHARES
        .iter()
        .map(|min_share| KnnSweepRow { min_share: *min_share, answered: 0, correct: 0 })
        .collect();
    let (mut imported, mut neighbours) = (0usize, 0usize);
    for case in &scored {
        let expected = folded_tier(&case.expected, offered).unwrap_or_else(|| case.expected.clone());
        *by_expected.entry(expected.clone()).or_default() += 1;
        if let Some(lead) = &case.lead_tier {
            let lead = folded_tier(lead, offered).unwrap_or_else(|| lead.clone());
            lead_answered += 1;
            if lead == expected { lead_correct += 1; }
            if within_one_rung(&expected, &lead) { lead_within += 1; }
        }
        // One leave-one-out query per case: the case's own text never votes.
        let vote = knn
            .classify_excluding(&case.text, offered, min_rows, &case.text_sha)
            .await;
        if let Some(vote) = &vote {
            imported += vote.imported_votes;
            neighbours += vote.k;
            for row in sweep.iter_mut() {
                if vote.share >= row.min_share {
                    row.answered += 1;
                    if vote.tier == expected { row.correct += 1; }
                }
            }
            if vote.share >= default_share {
                knn_answered += 1;
                if vote.tier == expected { knn_correct += 1; }
                if within_one_rung(&expected, &vote.tier) { knn_within += 1; }
            }
        }
    }
    ProvenReport {
        cases: scored.len(),
        skipped,
        by_expected,
        knn_sweep: sweep,
        knn_at_default_share: TierScore::new(knn_answered, knn_correct, knn_within),
        lead: TierScore::new(lead_answered, lead_correct, lead_within),
        knn_imported_vote_share: if neighbours == 0 { 0.0 } else { imported as f64 / neighbours as f64 },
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

/// Today's UTC calendar date (`YYYY-MM-DD`) — the memory eval's stamp.
pub fn today_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    format_date(secs)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use async_trait::async_trait;

    use mnemo::memory::embedder::Embedder;
    use mnemo::EmbedderGetter;

    use super::*;
    use crate::mnemo2::dispatch_routing::RoutingMode;

    /// The four-label run: the routing question dispatch actually asks (all
    /// four rungs are offered whenever a hint may be shown).
    fn four() -> OfferedLabels {
        OfferedLabels { trivial: true, routine: true, involved: true, hard: true }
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
            source: Some("knn".to_string()),
            knn_label: None,
            knn_share: None,
            knn_k: None,
        }
    }

    /// A route row for a dispatch where the lead picked `lead`.
    fn led_route_row(worker: &str, text: &str, lead: Option<&str>) -> DispatchRoutingRow {
        let mut row = route_row(worker, text, None);
        if let DispatchRoutingRow::Route { lead_tier, .. } = &mut row {
            *lead_tier = lead.map(str::to_string);
        }
        row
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

    /// A deterministic token-hash embedder: distinct texts get distinct
    /// vectors, which the zero-vector `ColdEmbedder` cannot do.
    struct TokenEmbedder;

    #[async_trait]
    impl Embedder for TokenEmbedder {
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

    #[test]
    fn dates_format_as_utc_days() {
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(1_700_000_000), "2023-11-14");
        let today = today_utc();
        assert_eq!(today.len(), 10, "got: {today}");
        assert_eq!(today.as_bytes()[4], b'-');
    }

    #[test]
    fn plan_step_texts_parse_steps_and_continuations() {
        let plan = "# Plan\n\n- [x] 1. Kernel: sessions can skip per-turn routing — Files: src/headless/*. Details: add the flag.\n\n  The spawn struct gains `skip_turn_routing: true` on every Mnemo2 session.\n\n- [ ] 2. **Kernel: the shared routing question** (new module) — one question.\n\n## Acceptance scenarios\n\n- With mode off nothing is classified.\n";

        let steps = plan_step_texts(plan);
        assert_eq!(steps.len(), 2, "got: {steps:?}");
        assert_eq!(
            steps[0],
            "Kernel: sessions can skip per-turn routing — Files: src/headless/*. Details: add the flag. The spawn struct gains skip_turn_routing: true on every Mnemo2 session."
        );
        assert_eq!(steps[1], "Kernel: the shared routing question (new module) — one question.");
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

    #[test]
    fn proven_cases_carry_the_lead_tier() {
        let rows = vec![
            led_route_row("a", "alpha", Some("high")),
            outcome_row("a", Some("routine")),
            led_route_row("b", "beta", None),
            outcome_row("b", Some("routine")),
            led_route_row("c", "gamma", Some("difficult")),
            outcome_row("c", Some("high")),
            led_route_row("d", "delta", Some("auto")),
            outcome_row("d", Some("routine")),
        ];
        let cases = proven_cases(&rows);
        let lead: BTreeMap<&str, Option<&str>> = cases
            .iter()
            .map(|case| (case.text.as_str(), case.lead_tier.as_deref()))
            .collect();
        assert_eq!(lead["alpha"], Some("high"));
        assert_eq!(lead["beta"], None);
        // A legacy id converts; an `auto` pick is no tier at all.
        assert_eq!(lead["gamma"], Some("high"));
        assert_eq!(lead["delta"], None);
    }

    #[tokio::test]
    async fn evaluate_proven_excludes_the_case_itself() {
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
        let report = evaluate_proven(&cases, &knn, four(), 1).await;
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
        assert_eq!(report.knn_at_default_share.answered, 0);
        assert_eq!(report.knn_imported_vote_share, 0.0);
        // Without the exclusion the very same query answers — the exclusion is
        // what removed the vote.
        assert!(knn.classify(&cases[0].text, four(), 1).await.is_some());
        // The lead picked `routine` for this dispatch (route_row's lead tier).
        assert_eq!(report.lead.answered, 1);
        assert_eq!(report.lead.correct, 1);
        assert!((report.lead.exact - 1.0).abs() < 1e-9);
        let json = serde_json::to_value(&report).expect("the report serializes");
        assert!(json.get("knn_at_default_share").is_some());
        assert!(json.get("lead").is_some());
    }

    #[tokio::test]
    async fn evaluate_proven_counts_a_neighbours_vote() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let rows = vec![
            route_row("a", "alpha beta gamma", None),
            outcome_row("a", Some("routine")),
            route_row("b", "alpha beta delta", None),
            outcome_row("b", Some("routine")),
        ];
        append_rows(&path, &rows);
        let getter: EmbedderGetter = Arc::new(|| Arc::new(TokenEmbedder) as Arc<dyn Embedder>);
        let knn = RouteKnn::new(getter, path);
        let cases = proven_cases(&rows);
        assert_eq!(cases.len(), 2);
        let report = evaluate_proven(&cases, &knn, four(), 1).await;
        // Each case excludes itself; the other worker votes routine at share 1.0.
        assert_eq!(report.knn_at_default_share.answered, 2);
        assert_eq!(report.knn_at_default_share.correct, 2);
        let half = report
            .knn_sweep
            .iter()
            .find(|row| (row.min_share - 0.5).abs() < 1e-9)
            .expect("the sweep starts at 0.5");
        assert_eq!(half.answered, 2);
    }

    #[tokio::test]
    async fn evaluate_proven_scores_the_lead_tier() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let rows = vec![
            led_route_row("a", "alpha", Some("medium")),
            outcome_row("a", Some("routine")),
            led_route_row("c", "gamma", Some("high")),
            outcome_row("c", Some("high")),
            led_route_row("b", "beta", None),
            outcome_row("b", Some("routine")),
        ];
        append_rows(&path, &rows);
        let getter: EmbedderGetter = Arc::new(|| Arc::new(TokenEmbedder) as Arc<dyn Embedder>);
        let knn = RouteKnn::new(getter, path);
        let cases = proven_cases(&rows);
        assert_eq!(cases.len(), 3);
        // The kNN floor is not met, so only the lead's tier is scored.
        let report = evaluate_proven(&cases, &knn, four(), 30).await;
        assert_eq!(report.lead.answered, 2);
        assert_eq!(report.lead.correct, 1);
        assert!((report.lead.exact - 0.5).abs() < 1e-9);
        // `medium` is one rung from `routine`, so both answers are within one.
        assert!((report.lead.within_one - 1.0).abs() < 1e-9);
        assert_eq!(report.knn_at_default_share.answered, 0);
    }
}

// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Mnemo2's dispatch routing settings commands — the backend of
//! Settings > Tiers: the top control (who picks the tier: off / shadow /
//! suggest / auto, stored as the `mnemo2.toml` `[routing]` mode), the
//! `[routing]` snapshot and the routing log summary. Everything here
//! reads or writes Mnemo2's own `mnemo2.toml` and the dispatch routing
//! log; the shared `config.toml` is never written.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::State;

use mnemo::RouteKnn;

use crate::mnemo2::dispatch_routing;
use crate::mnemo2::ipc::{settings_refresh, settings_setup, Mnemo2State};
use crate::mnemo2::runtime::LeadRuntime;
use crate::mnemo2::team::TeamRuntime;

// The Settings > Tiers top control

/// The Settings > Tiers top control: who picks the tier.
#[derive(Debug, Clone, Serialize)]
pub struct TiersTopControlWire {
    /// The saved choice: `off`, `shadow`, `suggest` or `auto`.
    pub choice: String,
    /// Real labelled workers the kNN counts toward its floor (`0` with no team
    /// open; imported `label_import` labels never count).
    pub knn_rows: usize,
    /// The labelled-worker count the kNN answers from (`knn_min_rows`).
    pub knn_min_rows: usize,
}

/// The choice's exact write (design §7.1): the mnemo2.toml `[routing]`
/// mode, and nothing else — the shared `config.toml` stays exactly as it
/// is. Pure, so the tests can pin every row of the table and the command
/// stays a thin caller.
pub fn tiers_top_control_writes(choice: &str) -> Result<dispatch_routing::RoutingMode, String> {
    match choice {
        "off" => Ok(dispatch_routing::RoutingMode::Off),
        "shadow" => Ok(dispatch_routing::RoutingMode::Shadow),
        "suggest" => Ok(dispatch_routing::RoutingMode::Suggest),
        "auto" => Ok(dispatch_routing::RoutingMode::Auto),
        other => Err(format!(
            "unknown tier choice `{other}` — pick one of: off, shadow, suggest, auto"
        )),
    }
}

/// Assemble the control's wire: the saved choice and the kNN labelled-worker
/// count, read from the same file the save path writes.
async fn tiers_top_control_read(
    config_dir: &Path,
    runtime: Option<Arc<LeadRuntime>>,
) -> TiersTopControlWire {
    let routing = dispatch_routing::load_routing_settings(config_dir);
    let team = match runtime.as_ref() {
        Some(runtime) => runtime.team_handle().await.ok(),
        None => None,
    };
    let knn_rows = tiers_knn_rows(team.and_then(|team| team.route_knn())).await;
    TiersTopControlWire {
        choice: mode_key(routing.mode).to_string(),
        knn_rows,
        knn_min_rows: routing.knn_min_rows,
    }
}

/// The Tiers top control's kNN count: REAL labelled workers only (plan
/// d4d7605c). The page compares it with `knn_min_rows` and says "Learned
/// from N finished workers", so imported `label_import` rows must not raise
/// it — they vote at half weight but never count toward the floor, and
/// counting them would claim learning the overlay cannot answer.
async fn tiers_knn_rows(knn: Option<Arc<RouteKnn>>) -> usize {
    match knn {
        Some(knn) => knn.real_label_count().await,
        None => 0,
    }
}

/// The top control's status (design §7.1): the saved choice plus the kNN
/// labelled-worker count.
#[tauri::command]
pub async fn tiers_top_control_status(
    state: State<'_, Mnemo2State>,
) -> Result<TiersTopControlWire, String> {
    let (setup, runtime) = settings_setup(&state).await?;
    Ok(tiers_top_control_read(setup.config_dir(), runtime).await)
}

/// Save the top control's choice in one call (design §7.1): the mnemo2.toml
/// `[routing]` mode, through the sanctioned write path, then reload the
/// open team and the engine's config. The shared `config.toml` is not
/// written. Returns the fresh wire.
#[tauri::command]
pub async fn save_tiers_top_control(
    state: State<'_, Mnemo2State>,
    choice: String,
) -> Result<TiersTopControlWire, String> {
    let (setup, runtime) = settings_setup(&state).await?;
    let team = match runtime.as_ref() {
        Some(runtime) => runtime.team_handle().await.ok(),
        None => None,
    };
    save_tiers_top_control_core(setup.config_dir(), &choice, team.as_deref())?;
    settings_refresh(runtime.clone()).await?;
    Ok(tiers_top_control_read(setup.config_dir(), runtime).await)
}

/// The `save_tiers_top_control` core — the one write without the Tauri
/// state, so the tests can pin it against a temp config dir: the mnemo2.toml
/// mode (plus a live team's reload, when one is handed in). The shared
/// `config.toml` is not written.
pub(crate) fn save_tiers_top_control_core(
    config_dir: &Path,
    choice: &str,
    team: Option<&TeamRuntime>,
) -> Result<(), String> {
    let mode = tiers_top_control_writes(choice)?;
    update_routing_settings(config_dir, team, |settings| settings.mode = mode)
}

// Mnemo2 dispatch routing (plan 2ba2168a, design §4.9/§4.10)

/// The Mnemo2 routing snapshot: the global `mnemo2.toml` `[routing]` table
/// and the log summary.
#[derive(Debug, Clone, Serialize)]
pub struct RoutingSettingsWire {
    /// The `[routing]` table (`RoutingSettings::default()` when absent).
    pub settings: dispatch_routing::RoutingSettings,
    /// Counts over `dispatch_routing.jsonl`.
    pub summary: RoutingLogSummary,
}

/// The `[routing]` table and the log summary, read from disk.
#[tauri::command]
pub async fn routing_settings_status(
    state: State<'_, Mnemo2State>,
) -> Result<RoutingSettingsWire, String> {
    let (setup, _) = settings_setup(&state).await?;
    Ok(routing_settings_wire(setup.config_dir()))
}

/// The write core: write the `[routing]` table, then reload a live team's
/// copy so the next dispatch acts on it (review R1). The top control's mode
/// write lands here through [`update_routing_settings`]; with no team open
/// there is nothing to reload and the next `TeamRuntime::open` reads the
/// file itself.
pub fn apply_routing_settings(
    config_dir: &Path,
    settings: &dispatch_routing::RoutingSettings,
    team: Option<&TeamRuntime>,
) -> Result<(), String> {
    dispatch_routing::save_routing_settings(config_dir, settings)?;
    if let Some(team) = team {
        team.reload_routing_settings();
    }
    Ok(())
}

/// One writer at a time for `[routing]`: the top control's mode write takes
/// this lock, so its load-modify-save cycle can never interleave with
/// another writer's.
static ROUTING_WRITE: Mutex<()> = Mutex::new(());

/// Load `[routing]`, apply one change, and land it through
/// [`apply_routing_settings`] — under the [`ROUTING_WRITE`] lock, so writers
/// serialize. The lock is never held across an await: this is a sync
/// function, and its callers keep their async work outside it.
pub fn update_routing_settings(
    config_dir: &Path,
    team: Option<&TeamRuntime>,
    change: impl FnOnce(&mut dispatch_routing::RoutingSettings),
) -> Result<(), String> {
    let _guard = ROUTING_WRITE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let mut settings = dispatch_routing::load_routing_settings(config_dir);
    change(&mut settings);
    apply_routing_settings(config_dir, &settings, team)
}

/// The dispatch routing log summarised for the page.
#[tauri::command]
pub fn routing_log_summary() -> RoutingLogSummary {
    routing_log_summary_read()
}

/// Assemble the page's routing snapshot from `config_dir`.
pub fn routing_settings_wire(config_dir: &Path) -> RoutingSettingsWire {
    RoutingSettingsWire {
        settings: dispatch_routing::load_routing_settings(config_dir),
        summary: routing_log_summary_read(),
    }
}

/// The dispatch routing log summarised for the page: how many decisions
/// each mode made, how often the routing hint agreed with the lead, how
/// accurate the hint and the lead were against the derived outcome labels,
/// and how the overrides and nudges went (design §4.8/§4.10).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RoutingLogSummary {
    /// Decisions (`route` rows) per mode, keyed `off`/`shadow`/`suggest`/`auto`.
    pub decisions_by_mode: BTreeMap<String, usize>,
    /// Share of hinted workers with a lead tier whose hint equals the lead
    /// tier.
    pub agreement_rate: Option<f64>,
    /// Share of hinted labelled workers whose hint tier equals the outcome
    /// label.
    pub hint_accuracy: Option<f64>,
    /// Share of labelled workers with a lead tier whose lead tier equals the
    /// outcome label.
    pub lead_accuracy: Option<f64>,
    /// Workers with a derived outcome label.
    pub labelled: usize,
    /// Reroutes per source (`lead` / `user`).
    pub overrides_by_source: BTreeMap<String, usize>,
    /// Nudge rows emitted.
    pub nudges: usize,
    /// Nudges a later reroute row recorded as acted on (`nudged: true`).
    pub nudges_acted_on: usize,
}

/// The mode's key in [`RoutingLogSummary::decisions_by_mode`] — the log's own
/// spelling.
fn mode_key(mode: dispatch_routing::RoutingMode) -> &'static str {
    match mode {
        dispatch_routing::RoutingMode::Off => "off",
        dispatch_routing::RoutingMode::Shadow => "shadow",
        dispatch_routing::RoutingMode::Suggest => "suggest",
        dispatch_routing::RoutingMode::Auto => "auto",
    }
}

/// Read every row of the dispatch routing log. A missing log is no rows; an
/// unparseable line is skipped (the log is append-only and may be torn).
fn read_dispatch_rows() -> Vec<dispatch_routing::DispatchRoutingRow> {
    let Ok(text) = std::fs::read_to_string(dispatch_routing::dispatch_routing_log_path())
    else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Read and summarise the log.
pub fn routing_log_summary_read() -> RoutingLogSummary {
    summarize_rows(&read_dispatch_rows())
}

/// The tier a route row's kNN routing hint named: the row's `tier`, else its
/// `knn_label` mapped to a tier (a label such as `involved`, or already a
/// ladder tier id).
fn route_hint_tier(tier: Option<&str>, knn_label: Option<&str>) -> Option<String> {
    if let Some(tier) = tier {
        return Some(tier.to_string());
    }
    let label = knn_label?;
    if let Some(tier) = mnemo::route_question::tier_for_label(label) {
        return Some(tier.to_string());
    }
    matches!(label, "trivial" | "routine" | "medium" | "high").then(|| label.to_string())
}

/// The counting behind [`routing_log_summary_read`] — pure, so the tests feed
/// it fixture rows.
pub fn summarize_rows(rows: &[dispatch_routing::DispatchRoutingRow]) -> RoutingLogSummary {
    use dispatch_routing::DispatchRoutingRow as Row;

    let mut summary = RoutingLogSummary::default();
    let mut hint_tier: BTreeMap<&str, String> = BTreeMap::new();
    let mut lead_tier: BTreeMap<&str, &str> = BTreeMap::new();
    let mut nudged: BTreeSet<&str> = BTreeSet::new();
    let mut acted: BTreeSet<&str> = BTreeSet::new();

    for row in rows {
        match row {
            Row::Route { mode, tier, cleared, lead_tier: lead, worker_id, source, knn_label, .. } => {
                *summary.decisions_by_mode.entry(mode_key(*mode).to_string()).or_default() += 1;
                // Only a cleared kNN vote is a routing hint; old rows written
                // by the retired classifier (source "laya" or none) never are.
                if *cleared && source.as_deref() == Some("knn") {
                    if let Some(hint) = route_hint_tier(tier.as_deref(), knn_label.as_deref()) {
                        hint_tier.insert(worker_id.as_str(), hint);
                    }
                }
                if let Some(lead) = lead.as_deref().filter(|lead| *lead != "auto") {
                    lead_tier.insert(worker_id.as_str(), lead);
                }
            }
            Row::LeadReroute { worker_id, nudged: was_nudged, .. } => {
                *summary
                    .overrides_by_source
                    .entry("lead".to_string())
                    .or_default() += 1;
                if *was_nudged {
                    acted.insert(worker_id.as_str());
                }
            }
            Row::UserReroute { worker_id, nudged: was_nudged, .. } => {
                *summary
                    .overrides_by_source
                    .entry("user".to_string())
                    .or_default() += 1;
                if *was_nudged {
                    acted.insert(worker_id.as_str());
                }
            }
            Row::Nudge { worker_id, .. } => {
                summary.nudges += 1;
                nudged.insert(worker_id.as_str());
            }
            Row::LeadOverride { .. }
            | Row::NudgeIgnored { .. }
            | Row::Outcome { .. }
            // A revert is a merge-quality fact, not a routing decision: it
            // never moves a routing number (plan dac2028d).
            | Row::Reverted { .. } => {}
            // An imported label is training data for the kNN overlay, not a
            // routing decision, and names no worker: it moves no routing
            // number (plan d4d7605c).
            | Row::LabelImport { .. } => {}
        }
    }
    summary.nudges_acted_on = nudged.intersection(&acted).count();

    let mut agreed = 0;
    let mut compared = 0;
    for (worker, hint) in &hint_tier {
        if let Some(lead) = lead_tier.get(worker) {
            compared += 1;
            if hint.as_str() == *lead {
                agreed += 1;
            }
        }
    }
    summary.agreement_rate = (compared > 0).then(|| agreed as f64 / compared as f64);

    let (mut hint_right, mut hint_labelled, mut lead_right, mut lead_labelled) = (0, 0, 0, 0);
    for row in rows {
        let Row::Outcome { worker_id, label: Some(label), .. } = row else {
            continue;
        };
        summary.labelled += 1;
        let worker = worker_id.as_str();
        if let Some(hint) = hint_tier.get(worker) {
            hint_labelled += 1;
            if hint == label {
                hint_right += 1;
            }
        }
        if let Some(lead) = lead_tier.get(worker) {
            lead_labelled += 1;
            if *lead == label.as_str() {
                lead_right += 1;
            }
        }
    }
    summary.hint_accuracy = (hint_labelled > 0).then(|| hint_right as f64 / hint_labelled as f64);
    summary.lead_accuracy = (lead_labelled > 0).then(|| lead_right as f64 / lead_labelled as f64);
    summary
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use mnemo::memory::embedder::Embedder;
    use mnemo::EmbedderGetter;

    /// A stub embedder: every text becomes the same non-zero vector. Only
    /// the kNN's counting is under test here, never its votes.
    struct CountingEmbedder;

    #[async_trait]
    impl Embedder for CountingEmbedder {
        async fn embed(&self, _text: &str) -> Vec<f32> {
            vec![1.0; 8]
        }

        fn model_id(&self) -> &str {
            "counting-test"
        }
    }

    #[test]
    fn the_top_control_refuses_unknown_choices() {
        let err = tiers_top_control_writes("decisions").expect_err("refused");
        assert!(err.contains("off, shadow, suggest, auto"), "{err}");
    }

    #[tokio::test]
    async fn imported_labels_do_not_raise_the_tiers_worker_count() {
        // The Tiers page compares this count with knn_min_rows and says
        // "Learned from N finished workers": imported label rows vote at
        // half weight but never count toward the floor (plan d4d7605c), so
        // 29 real labels plus 50 imports must read 29, not 79 — or the page
        // would claim learning the overlay cannot answer.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("open routing log");
        for index in 0..29 {
            let worker = format!("worker-{index}");
            writeln!(
                file,
                "{}",
                serde_json::json!({"event": "route", "worker_id": worker, "text": "a routed step"})
            )
            .expect("route row");
            writeln!(
                file,
                "{}",
                serde_json::json!({"event": "outcome", "worker_id": worker, "label": "routine"})
            )
            .expect("outcome row");
        }
        for index in 0..50 {
            writeln!(
                file,
                "{}",
                serde_json::json!({
                    "event": "label_import",
                    "case_id": "ab12",
                    "text": format!("an imported step {index}"),
                    "tier": "high",
                    "origin": "judged",
                    "judge": "opus",
                    "source_ref": "synthetic",
                })
            )
            .expect("import row");
        }
        drop(file);
        let embedder: Arc<CountingEmbedder> = Arc::new(CountingEmbedder);
        let getter: EmbedderGetter = Arc::new(move || embedder.clone() as Arc<dyn Embedder>);
        let knn = RouteKnn::new(getter, path);
        assert_eq!(knn.indexed_rows().await, 79, "the overlay indexes them all");
        assert_eq!(
            tiers_knn_rows(Some(Arc::new(knn))).await,
            29,
            "the page counts real labelled workers only"
        );
        assert_eq!(tiers_knn_rows(None).await, 0);
    }

    #[tokio::test]
    async fn the_top_control_writes_only_the_dispatch_mode() {
        let dir = tempfile::tempdir().expect("config dir");
        let config =
            "[general]\nsafety = \"auto-approve-project\"\n\n[context]\nsummarize_at_fill_rate = 0.5\n";
        std::fs::write(dir.path().join("config.toml"), config).expect("write config.toml");
        std::fs::write(dir.path().join("mnemo2.toml"), "[ui]\ncompact = true\n")
            .expect("write mnemo2.toml");

        for (choice, mode) in [
            ("off", dispatch_routing::RoutingMode::Off),
            ("shadow", dispatch_routing::RoutingMode::Shadow),
            ("suggest", dispatch_routing::RoutingMode::Suggest),
            ("auto", dispatch_routing::RoutingMode::Auto),
        ] {
            save_tiers_top_control_core(dir.path(), choice, None).expect("save choice");
            let settings = dispatch_routing::load_routing_settings(dir.path());
            assert_eq!(settings.mode, mode, "{choice}: the mnemo2.toml mode");

            // The shared config is never written: only the mnemo2.toml mode
            // moves.
            assert_eq!(
                std::fs::read_to_string(dir.path().join("config.toml")).expect("read config.toml"),
                config,
                "{choice}: config.toml stays byte-identical"
            );
            let text = std::fs::read_to_string(dir.path().join("mnemo2.toml"))
                .expect("read mnemo2.toml");
            let parsed: toml::Value = toml::from_str(&text).expect("mnemo2.toml parses");
            assert_eq!(
                parsed["ui"]["compact"],
                toml::Value::Boolean(true),
                "{choice}: the [ui] table survives"
            );

            let wire = tiers_top_control_read(dir.path(), None).await;
            assert_eq!(wire.choice, choice);
            assert_eq!(wire.knn_rows, 0);
            assert_eq!(wire.knn_min_rows, 30);
        }
    }

    #[tokio::test]
    async fn wires_carry_no_classifier_fields() {
        let dir = tempfile::tempdir().expect("config dir");
        let top = serde_json::to_value(tiers_top_control_read(dir.path(), None).await)
            .expect("serialize the top control");
        let mut keys: Vec<&str> = top
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["choice", "knn_min_rows", "knn_rows"]);

        let routing = serde_json::to_value(RoutingSettingsWire {
            settings: dispatch_routing::RoutingSettings::default(),
            summary: RoutingLogSummary::default(),
        })
        .expect("serialize the routing snapshot");
        assert!(routing.get("eval").is_none(), "no classifier eval record");
        let summary = routing.get("summary").expect("the summary");
        assert!(summary.get("hint_accuracy").is_some(), "the hint accuracy");
        assert!(summary.get("laya_accuracy").is_none(), "no classifier accuracy");
        assert!(summary.get("eval_date").is_none(), "no classifier eval date");
    }

    fn route_row(
        worker: &str,
        mode: dispatch_routing::RoutingMode,
        tier: Option<&str>,
        cleared: bool,
        lead: Option<&str>,
        source: Option<&str>,
    ) -> dispatch_routing::DispatchRoutingRow {
        dispatch_routing::DispatchRoutingRow::Route {
            ts: 1,
            worker_id: worker.to_string(),
            plan_id: "p".to_string(),
            step: 1,
            mode,
            label: String::new(),
            tier: tier.map(str::to_string),
            confidence: 0.6,
            probabilities: BTreeMap::new(),
            threshold: 0.475,
            cleared,
            lead_tier: lead.map(str::to_string),
            ran_tier: tier.map(str::to_string),
            ran_model: None,
            text_sha256: String::new(),
            text: "text".to_string(),
            skip: None,
            source: source.map(str::to_string),
            knn_label: None,
            knn_share: None,
            knn_k: None,
        }
    }

    fn outcome_row(
        worker: &str,
        final_tier: &str,
        label: Option<&str>,
    ) -> dispatch_routing::DispatchRoutingRow {
        dispatch_routing::DispatchRoutingRow::Outcome {
            ts: 2,
            worker_id: worker.to_string(),
            plan_id: "p".to_string(),
            step: 1,
            status: "merged".to_string(),
            final_tier: final_tier.to_string(),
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

    fn reroute_row(
        worker: &str,
        lead: bool,
        nudged: bool,
    ) -> dispatch_routing::DispatchRoutingRow {
        if lead {
            dispatch_routing::DispatchRoutingRow::LeadReroute {
                ts: 3,
                worker_id: worker.to_string(),
                plan_id: "p".to_string(),
                step: 1,
                from_tier: "routine".to_string(),
                to_tier: "high".to_string(),
                from_model: None,
                to_model: None,
                status: "running".to_string(),
                review_rounds: 0,
                fix_rounds: 0,
                nudged,
            }
        } else {
            dispatch_routing::DispatchRoutingRow::UserReroute {
                ts: 3,
                worker_id: worker.to_string(),
                plan_id: "p".to_string(),
                step: 1,
                from_tier: "routine".to_string(),
                to_tier: "trivial".to_string(),
                from_model: None,
                to_model: None,
                status: "running".to_string(),
                review_rounds: 0,
                fix_rounds: 0,
                nudged,
            }
        }
    }

    fn nudge_row(worker: &str) -> dispatch_routing::DispatchRoutingRow {
        dispatch_routing::DispatchRoutingRow::Nudge {
            ts: 4,
            worker_id: worker.to_string(),
            plan_id: "p".to_string(),
            step: 1,
            reason: "strikes".to_string(),
            from_tier: "routine".to_string(),
            to_tier: "high".to_string(),
            detail: "stuck".to_string(),
        }
    }

    #[test]
    fn summary_counts_hint_agreement_and_accuracy() {
        use dispatch_routing::RoutingMode;

        let rows = vec![
            // Two shadow decisions with a lead tier, one of each kind.
            route_row("w1", RoutingMode::Shadow, Some("routine"), true, Some("routine"), Some("knn")),
            route_row("w2", RoutingMode::Shadow, Some("trivial"), true, Some("routine"), Some("knn")),
            // An off-mode decision: no hint cleared, the lead ran.
            route_row("w3", RoutingMode::Off, None, false, Some("high"), None),
            // A suggest decision with no lead tier: hinted, not compared.
            route_row("w4", RoutingMode::Suggest, Some("high"), true, None, Some("knn")),
            // A legacy classifier row: cleared, but never a routing hint.
            route_row("w5", RoutingMode::Shadow, Some("high"), true, Some("high"), Some("laya")),
            reroute_row("w1", true, true),
            reroute_row("w2", false, false),
            nudge_row("w1"),
            nudge_row("w2"),
            outcome_row("w1", "routine", Some("routine")),
            outcome_row("w2", "routine", Some("high")),
            outcome_row("w3", "high", Some("high")),
            outcome_row("w4", "trivial", Some("routine")),
            outcome_row("w5", "high", Some("routine")),
        ];

        let summary = summarize_rows(&rows);
        assert_eq!(
            summary.decisions_by_mode.get("shadow"),
            Some(&3),
            "{:?}",
            summary.decisions_by_mode
        );
        assert_eq!(summary.decisions_by_mode.get("off"), Some(&1));
        assert_eq!(summary.decisions_by_mode.get("suggest"), Some(&1));
        // Hint versus the lead: w1 agrees, w2 does not, w4 has no lead tier
        // and w5 is not a hint.
        assert_eq!(summary.agreement_rate, Some(0.5));
        // Accuracy against the derived labels: the hint is right for w1 only
        // (w2 and w4 are wrong); the lead is right for w1 and w3.
        assert!((summary.hint_accuracy.expect("hint accuracy") - 1.0 / 3.0).abs() < 1e-12);
        assert_eq!(summary.lead_accuracy, Some(0.5));
        assert_eq!(summary.labelled, 5);
        assert_eq!(summary.overrides_by_source.get("lead"), Some(&1));
        assert_eq!(summary.overrides_by_source.get("user"), Some(&1));
        assert_eq!(summary.nudges, 2);
        assert_eq!(summary.nudges_acted_on, 1);
    }
}

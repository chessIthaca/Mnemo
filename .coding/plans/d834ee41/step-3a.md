**Sub-step 3.1 — routing settings: move the kept Tiers/routing commands into `routing_settings.rs`, delete `laya_settings.rs`**

Tool rule (applies to this whole sub-step): use Mnemo's own tools before Grep/Glob/shell grep. Use search / search_read to find code; before deleting or renaming any symbol run graph_impact on it (and graph_context for callers) and fix every caller in this sub-step; use memory_search for earlier decisions. Fall back to grep only for the exact-string checks in the Done checklist, TOML/JSON keys and string literals.

Context: Plan d834ee41 step 3 removes Laya from src-tauri. Steps 1 and 2 have already merged. After step 1, `classify_dispatch` is kNN-only, `TeamRuntime` has no classifier, `RoutingSettings`/`RoutingMode` are unchanged. After step 2, the frontend (`mnemo2/src`) no longer calls `laya_status`, `laya_setup`, `laya_disable`, `save_laya_settings`, `save_laya_hosted`, `laya_test_hosted` or `laya_check_start`, and its routing types live in `mnemo2/src/lib/routingSettings.ts`. Line numbers below are from before steps 1/2 and may have shifted: find code by symbol name.

Intent: keep only the routing/top-control part of `src-tauri/src/mnemo2/laya_settings.rs` in a new module `src-tauri/src/mnemo2/routing_settings.rs`, delete everything Laya-specific (install/setup/hosted/flags/status/held manager/event channel), and register the commands from the new path.

Files (exactly these):
1. NEW `src-tauri/src/mnemo2/routing_settings.rs`
2. DELETE `src-tauri/src/mnemo2/laya_settings.rs`
3. `src-tauri/src/mnemo2/mod.rs`
4. `src-tauri/src/mnemo2/laya_check.rs` (one `use` line only)
5. `src-tauri/src/mnemo2/dispatch_routing.rs` (test `training_readers_ignore_reverted_rows` only: two path edits)
6. `src-tauri/src/mnemo2/team/tests.rs` (one path edit, near the doc comment mentioning `apply_routing_settings`, about line 9328)

### 1. New `routing_settings.rs`, exact contents and order
Header: the same 3-line copyright header as other files. Module doc (no "Laya"):
```
//! Mnemo2's dispatch routing settings commands — the backend of
//! Settings > Tiers: the top control (who picks the tier: off / shadow /
//! suggest / auto, stored as the `mnemo2.toml` `[routing]` mode), the
//! `[routing]` snapshot and the routing log summary. Everything here
//! reads or writes Mnemo2's own `mnemo2.toml` and the dispatch routing
//! log; the shared `config.toml` is never written.
```
Imports (exactly; remove any that end up unused):
```rust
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
```
Items, in this order:

a) `TiersTopControlWire`:
```rust
#[derive(Debug, Clone, Serialize)]
pub struct TiersTopControlWire {
    /// The saved choice: `off`, `shadow`, `suggest` or `auto`.
    pub choice: String,
    /// Real labelled workers the kNN counts toward its floor (`0` with no team open; imported `label_import` labels never count).
    pub knn_rows: usize,
    /// The labelled-worker count the kNN answers from (`knn_min_rows`).
    pub knn_min_rows: usize,
}
```
NO `laya_status`, NO `checkpoint`.

b) `pub fn tiers_top_control_writes(choice: &str) -> Result<dispatch_routing::RoutingMode, String>`: copy verbatim from laya_settings.rs. Reword its doc to drop "[general.laya]"/"[general.routing]".

c) The read, with a NEW signature (takes the config dir, infallible):
```rust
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
```

d) `async fn tiers_knn_rows(knn: Option<Arc<RouteKnn>>) -> usize`: copy verbatim.

e) Commands:
```rust
#[tauri::command]
pub async fn tiers_top_control_status(
    state: State<'_, Mnemo2State>,
) -> Result<TiersTopControlWire, String> {
    let (setup, runtime) = settings_setup(&state).await?;
    Ok(tiers_top_control_read(setup.config_dir(), runtime).await)
}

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

pub(crate) fn save_tiers_top_control_core(
    config_dir: &Path,
    choice: &str,
    team: Option<&TeamRuntime>,
) -> Result<(), String> {
    let mode = tiers_top_control_writes(choice)?;
    update_routing_settings(config_dir, team, |settings| settings.mode = mode)
}
```
IMPORTANT: there is NO `start_laya_check` call any more (the old save started the Laya check).

f) `RoutingSettingsWire { pub settings: dispatch_routing::RoutingSettings, pub summary: RoutingLogSummary }` with `#[derive(Debug, Clone, Serialize)]`. NO `eval` field.

g) `routing_settings_status` command: copy verbatim (it calls `routing_settings_wire(setup.config_dir())`).

h) Copy verbatim: `apply_routing_settings`, `static ROUTING_WRITE: Mutex<()>`, `update_routing_settings`, the `routing_log_summary` command. In the docs, replace "the Laya check's gate application" with nothing: the top control is now the only writer, but keep the lock.

i) `pub fn routing_settings_wire(config_dir: &Path) -> RoutingSettingsWire { RoutingSettingsWire { settings: dispatch_routing::load_routing_settings(config_dir), summary: routing_log_summary_read() } }`

j) `RoutingLogSummary`, `#[derive(Debug, Clone, Default, PartialEq, Serialize)]`, fields in this order:
`decisions_by_mode: BTreeMap<String, usize>`, `agreement_rate: Option<f64>` (share of hinted workers with a lead tier whose hint equals the lead tier), `hint_accuracy: Option<f64>` (share of hinted labelled workers whose hint tier equals the outcome label), `lead_accuracy: Option<f64>` (share of labelled workers with a lead tier whose lead tier equals the outcome label), `labelled: usize`, `overrides_by_source: BTreeMap<String, usize>`, `nudges: usize`, `nudges_acted_on: usize`. NO `laya_accuracy`, NO `eval_date`.

k) `fn mode_key(...)` and `fn read_dispatch_rows()`: copy verbatim.

l) `pub fn routing_log_summary_read() -> RoutingLogSummary { summarize_rows(&read_dispatch_rows()) }`. No eval record any more.

m) The hint helper and `summarize_rows`, exactly:
```rust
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
            // LeadReroute / UserReroute / Nudge arms: copy VERBATIM from laya_settings.rs.
            Row::LeadOverride { .. }
            | Row::NudgeIgnored { .. }
            | Row::Outcome { .. }
            | Row::Reverted { .. }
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
```
If the `Route` variant's field names differ after step 1, the compiler names them: keep the logic above. `mnemo::route_question` is a crate-root re-export and is allowed by tests/boundary.rs.

n) `#[cfg(test)] mod tests` with `use super::*;`, `use async_trait::async_trait;`, `use mnemo::memory::embedder::Embedder;`, `use mnemo::EmbedderGetter;` (NOT `mnemo::agent::failure_triage_knn::EmbedderGetter`). Tests:
- `the_top_control_refuses_unknown_choices`: copy verbatim.
- `imported_labels_do_not_raise_the_tiers_worker_count`: copy verbatim, together with its `CountingEmbedder` stub. It writes only into a tempdir.
- `the_top_control_writes_only_the_dispatch_mode` (REWRITTEN, no `Setup`, no `Config`, no `[general.laya]`): tempdir; write `config.toml` = `"[general]\nsafety = \"auto-approve-project\"\n\n[context]\nsummarize_at_fill_rate = 0.5\n"`; write `mnemo2.toml` = `"[ui]\ncompact = true\n"`. For each `(choice, mode)` in off/shadow/suggest/auto:
  - `save_tiers_top_control_core(dir.path(), choice, None)`;
  - assert `load_routing_settings(dir.path()).mode == mode`;
  - assert `config.toml` reads back byte-identical (proves the shared config is never written);
  - parse `mnemo2.toml` with `toml::from_str::<toml::Value>` and assert `["ui"]["compact"] == toml::Value::Boolean(true)`;
  - `let wire = tiers_top_control_read(dir.path(), None).await;` then assert `wire.choice == choice`, `wire.knn_rows == 0`, `wire.knn_min_rows == 30`.
- `wires_carry_no_classifier_fields` (NEW): serialize `tiers_top_control_read(dir.path(), None).await` (empty tempdir) with `serde_json::to_value`; assert the object's keys are exactly `["choice", "knn_min_rows", "knn_rows"]` (collect keys into a `BTreeSet` or a sorted Vec). Serialize `RoutingSettingsWire { settings: dispatch_routing::RoutingSettings::default(), summary: RoutingLogSummary::default() }`; assert it has no `"eval"` key, and that `summary` has a `"hint_accuracy"` key and no `"laya_accuracy"` / `"eval_date"` keys. Do NOT call `routing_settings_wire` / `routing_log_summary_read` in tests: they read the real `~/.mnemo` log.
- `summary_counts_hint_agreement_and_accuracy` (REPLACES `summary_counts_agreement_and_accuracy`). Copy the helpers `route_row`, `outcome_row`, `reroute_row`, `nudge_row` verbatim from laya_settings.rs tests, but give `route_row` one more trailing parameter `source: Option<&str>` that fills `source: source.map(str::to_string)`. Rows:
  ```
  route_row("w1", Shadow,  Some("routine"), true,  Some("routine"), Some("knn")),
  route_row("w2", Shadow,  Some("trivial"), true,  Some("routine"), Some("knn")),
  route_row("w3", Off,     None,            false, Some("high"),    None),
  route_row("w4", Suggest, Some("high"),    true,  None,            Some("knn")),
  route_row("w5", Shadow,  Some("high"),    true,  Some("high"),    Some("laya")), // legacy row: not a hint
  reroute_row("w1", true, true), reroute_row("w2", false, false),
  nudge_row("w1"), nudge_row("w2"),
  outcome_row("w1", "routine", Some("routine")),
  outcome_row("w2", "routine", Some("high")),
  outcome_row("w3", "high",    Some("high")),
  outcome_row("w4", "trivial", Some("routine")),
  outcome_row("w5", "high",    Some("routine")),
  ```
  Assert:
  - decisions_by_mode shadow=3, off=1, suggest=1;
  - `agreement_rate == Some(0.5)` (w1 agrees, w2 does not, w4 has no lead, w5 is not a hint);
  - `hint_accuracy` ≈ 1/3 (w1 right, w2 and w4 wrong; use `(x - 1.0/3.0).abs() < 1e-12`);
  - `lead_accuracy == Some(0.5)` (w1 and w3 right, w2 and w5 wrong);
  - `labelled == 5`;
  - overrides lead=1, user=1;
  - `nudges == 2`, `nudges_acted_on == 1`.
- Do NOT port: the `fixture()`/`doctor_installed_laya` helpers or the `status_*`, `save_rejects_enabled_*`, `disable_*`, `hosted_*`, `save_laya_hosted_*`, `apply_laya_backend_*`, `laya_test_hosted_*`, `setup_*`, `settling_*`, `a_settled_manager_*` tests. They test deleted code.

### 2. Delete `src-tauri/src/mnemo2/laya_settings.rs` entirely
That removes `LAYA_EVENT_CHANNEL` (`mnemo2://laya-event`), `HELD_SETUP_MANAGER`, `SETUP_IN_FLIGHT`, `LayaFlagsWire`, `LayaStatusWire`, `LayaHostedTestWire`, `LayaFlagsPatch`, `laya_status_read`, `HostedSave`, `save_laya_hosted_core`, `apply_laya_backend`, `laya_status_word`, `laya_setup_core`, `laya_disable_core`, `save_laya_settings_core`, `spawn_laya_forwarder`, `settle_held_manager(_core)`, `stop_held_manager`, and the commands `laya_status`, `laya_setup`, `laya_disable`, `save_laya_settings`, `save_laya_hosted`, `laya_test_hosted`.

### 3. `mod.rs`
- Replace the `pub mod laya_settings;` declaration (and its 3-line doc, near "The Laya decision-model settings commands") with:
  ```rust
  /// Settings > Tiers: the top control, the `[routing]` snapshot and the
  /// routing log summary.
  pub mod routing_settings;
  ```
- In `tauri::generate_handler![...]`:
  - DELETE `laya_settings::laya_status,`, `laya_settings::laya_setup,`, `laya_settings::laya_disable,`, `laya_settings::save_laya_settings,`, `laya_settings::save_laya_hosted,`, `laya_settings::laya_test_hosted,`.
  - REPLACE `laya_settings::routing_settings_status,` with `routing_settings::routing_settings_status,`; `laya_settings::routing_log_summary,` with `routing_settings::routing_log_summary,`; `laya_settings::tiers_top_control_status,` with `routing_settings::tiers_top_control_status,`; `laya_settings::save_tiers_top_control,` with `routing_settings::save_tiers_top_control,`.
  - KEEP `laya_check::laya_check_start,` (removed in sub-step 3.2), `ipc::laya_learnings_offers,` and `ipc::laya_learnings_decide,`.
- In the exit hook (inside `let shutdown = async move { ... }` after `state.shutdown().await;`): DELETE the 4-line comment ("A settings-installed sidecar that no lead adopted…") and the `laya_settings::stop_held_manager();` line.

### 4. `laya_check.rs`
Change `use crate::mnemo2::laya_settings::update_routing_settings;` to `use crate::mnemo2::routing_settings::update_routing_settings;`. Also replace `laya_settings::` with `routing_settings::` in its module doc. Nothing else: the file is deleted in 3.2.

### 5. `dispatch_routing.rs`
In test `training_readers_ignore_reverted_rows`: `crate::mnemo2::laya_settings::summarize_rows` becomes `crate::mnemo2::routing_settings::summarize_rows` (2 places). Nothing else.

### 6. `team/tests.rs`
`crate::mnemo2::laya_settings::apply_routing_settings` becomes `crate::mnemo2::routing_settings::apply_routing_settings`.

Rules and edge cases:
- `save_tiers_top_control` must not start any check and must not write `config.toml`.
- The command NAMES `tiers_top_control_status`, `save_tiers_top_control`, `routing_settings_status` and `routing_log_summary` are unchanged (the frontend invokes them by string).

Traps:
- `#![deny(warnings)]` is in `src-tauri/src/lib.rs`: any unused import or private dead function fails the build. Remove imports you no longer need (e.g. `Deserialize`, `AtomicBool`, `Emitter`, `Manager` are not needed in the new file).
- The module is gated behind the `mnemo2` feature. `cargo test -p mnemo-app --lib X` WITHOUT `--features mnemo2` compiles no mnemo2 code and "passes" with 0 tests. Always pass `--features mnemo2`.
- `every_frontend_invoke_string_is_a_registered_command` (`mod.rs` tests): if it fails naming `laya_status`/`laya_setup`/…, step 2 has not merged. STOP and report; do not re-register.
- tests/boundary.rs: production code may use only `mnemo::headless::*`, `mnemo::app::*` and bare crate-root `mnemo::X` paths (`mnemo::RouteKnn`, `mnemo::route_question`). Never `mnemo::agent::...` in non-test code.
- Tests never touch the real `~/.mnemo`: tempdirs only.
- Do not run `cargo fmt --all`.

Tests (by name; all in `routing_settings.rs` unless noted):
- `the_top_control_refuses_unknown_choices`: unknown choice rejected with the option list.
- `imported_labels_do_not_raise_the_tiers_worker_count`: the kNN count shows real labels only.
- `the_top_control_writes_only_the_dispatch_mode`: each choice writes only the `[routing]` mode; `config.toml` and the other mnemo2.toml tables stay byte-identical; the read returns the same choice.
- `wires_carry_no_classifier_fields`: the top-control wire has exactly `choice`/`knn_rows`/`knn_min_rows`; the routing wire has no `eval`; the summary has `hint_accuracy` and no `laya_accuracy`/`eval_date`.
- `summary_counts_hint_agreement_and_accuracy`: hint metrics count only cleared kNN rows; legacy "laya" rows are excluded; lead accuracy uses the lead tier.
- `dispatch_routing::tests::training_readers_ignore_reverted_rows` (path updated) still passes.
- `mod.rs` `every_frontend_invoke_string_is_a_registered_command` still passes.

Done checklist:
- [ ] `cargo build --workspace`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib routing_settings`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib every_frontend_invoke_string_is_a_registered_command`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib training_readers_ignore_reverted_rows`
- [ ] `cargo test --workspace --no-fail-fast`
- [ ] `cargo clippy --workspace --all-targets` (zero warnings)
- [ ] `cargo test --test boundary` (from the repo root)
- [ ] `git grep -n "laya_settings" -- src-tauri` returns nothing

Don't touch: `src/` (kernel), `mnemo2/src`, `laya_check.rs` beyond the one import, `route_eval.rs`, `runtime.rs`, `ipc.rs`, `indexing.rs`, `team.rs`, `laya_learnings.rs`, `route_labels.rs`, `tauri.conf.json`.

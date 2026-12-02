**Sub-step 3.3 — route_eval: keep proven cases, score the kNN hint (leave-one-out) and the lead's tier; drop the Laya corpus eval; rewrite the `mnemo2_route_eval` example**

Tool rule (applies to this whole sub-step): use Mnemo's own tools before Grep/Glob/shell grep. Use search / search_read to find code; before deleting or renaming any symbol run graph_impact on it (and graph_context for callers) and fix every caller in this sub-step; use memory_search for earlier decisions. Fall back to grep only for the exact-string checks in the Done checklist, TOML/JSON keys and string literals.

Context: Plan d834ee41 step 3, context decision 8. Steps 1 and 2 have merged, and sub-steps 3.1–3.2 have merged (`laya_settings.rs` and `laya_check.rs` are gone). Nothing outside `route_eval.rs` and the example uses the Laya-eval items any more. Find code by symbol name.

Intent: `src-tauri/src/mnemo2/route_eval.rs` keeps only the dispatch-log case mining (still used elsewhere), the proven-tier cases and an eval that scores (a) the kNN overlay leave-one-out via `RouteKnn::classify_excluding` and (b) the lead's recorded `lead_tier`, both against proven labels. `mnemo2_route_eval` runs only that eval, with no classifier URL.

Files (exactly these):
1. `src-tauri/src/mnemo2/route_eval.rs`
2. DELETE `src-tauri/tests/fixtures/route_eval.jsonl` (its only user is `HAND_SET_JSONL`; `memory_eval.jsonl` stays)
3. `src-tauri/mnemo2-app/examples/mnemo2_route_eval.rs` (full rewrite)
4. `src-tauri/mnemo2-app/Cargo.toml` (comment only; keep the `[[example]] name = "mnemo2_route_eval"` block and `test = true`)
5. `src-tauri/src/mnemo2/mod.rs` (the doc comment above `pub mod route_eval;` only)

### 1. `route_eval.rs`

KEEP, verbatim unless noted. These have external users: `outcome_cases` (`dispatch_routing.rs` and `team/tests.rs` tests), `plan_step_texts` (`route_labels.rs`), `today_utc` (`mnemo2_memory_eval` example).
- `EvalCase` (rewrite its docs without "Laya": "one labelled case mined from the dispatch log: the routed text and the tier label it earned"), `strip_markdown`, `step_headline`, `plan_step_texts`, `outcome_cases`, `logged_tier_label`, `is_offered_label`, `fold_label`, `label_for_tier`, `ProvenCase` (gains a field, see below), `proven_tier`, `proven_cases` (changed, see below), `PROVEN_MIN_SHARES`, `TierScore` (+ `impl` with `fn new`), `KnnSweepRow`, `folded_tier`, `within_one_rung`, `format_date`, `today_utc`.

DELETE:
- `HAND_SET_JSONL`, `TIERS`, `GATE_START`, `GATE_STEP`, `GATE_COUNT`, `TARGET_ACCURACY`, `sweep_gates`, `HandRow`, `parse_hand_set`, `review_task_texts`, `history_corpus`, `first_prompt_twins`;
- `CaseScore` (+ impl), `ThresholdRow`, `threshold_table`, `suggested_gate`, `Miss`, `KnnEvalReport`, `EvalReport` (+ impl), `report`, `report_with_knn`, `evaluate_knn`;
- `NO_ANSWER`, `ConfusionRow`, `serialize_confusion`, `score_case`, `classify_corpus`, `DEAD_AFTER_MISSES`, `classify_checked`, `run_check`;
- `EvalRecord`, `route_eval_path`, `load_eval_record`, `save_eval_record`, `load_eval_record_at`, `save_eval_record_at`, `eval_record`, `eval_fingerprint`, `needs_check`, `apply_suggested_gates`, `check_summary`.

Imports afterwards (remove anything unused; the compiler is the judge):
```rust
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use mnemo::RouteKnn;
use mnemo::{route_question, text_sha256, OfferedLabels};
use mnemo::config::endpoints::{TierLadder, TIER_IDS};

use super::dispatch_routing::{DispatchRoutingRow, RoutingSettings};
```
(No `Deserialize`, `Path`, `PathBuf`, `AtomicUsize`, `training_log_dir`, `Answer` or `Classifier`.)

Module doc (replace entirely):
```
//! The routing eval's core: the dispatch log's labelled and proven cases,
//! and the proven-tier report the `mnemo2-app` package's
//! `mnemo2_route_eval` example prints — the kNN routing hint scored
//! leave-one-out and the lead's own recorded tier, both against the tiers
//! the log proves (plan d834ee41). Everything here is pure or reads only the
//! `RouteKnn` it is handed, so no test touches the network or `~/.mnemo`.
```

`ProvenCase`: add a 4th field after `expected`:
```rust
    /// The tier the lead passed for this worker (its kept route row's
    /// `lead_tier`, legacy ids converted); `None` when the lead passed
    /// `auto`, named no pickable tier, or the row predates the field.
    pub lead_tier: Option<String>,
```

`proven_cases`: the `texts` map becomes `BTreeMap<&str, (&str, Option<&str>)>`. In the first loop destructure `DispatchRoutingRow::Route { worker_id, text, skip, lead_tier, .. }` and insert `(text.as_str(), lead_tier.as_deref())`. The skip rule (`fix_downshift*` skip or empty text) is unchanged. Old logs still carry those rows even though step 1 stopped writing them. In the output:
```rust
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
```
(`proven_tier` converts legacy ids and returns `None` for `auto`, `escalate`, `custom` and unknown strings.)

`ProvenReport` (replace the struct):
```rust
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
```

`evaluate_proven` (replace; NEW signature without a classifier):
```rust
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
```
Write its doc comment without "Laya".

### Tests in `route_eval.rs`
Rebuild `mod tests` as follows. Imports: `use super::*;`, `use std::path::Path;`, `use async_trait::async_trait;`, `use crate::mnemo2::dispatch_routing::RoutingMode;`. No `Question`, no `Classifier`.
- Keep helpers `four()`, `route_row` (change its `source: Some("laya"...)` to `source: Some("knn".to_string())`), `outcome_row`, `reroute_row`, `override_row`, `import_row`, `TokenEmbedder`, `append_rows`. Delete `three()`, `two()`, `score`, `HandSetClassifier`, `CountingDeadClassifier`, `StubClassifier`, `stored_record`.
- Add the helper:
  ```rust
  fn led_route_row(worker: &str, text: &str, lead: Option<&str>) -> DispatchRoutingRow {
      let mut row = route_row(worker, text, None);
      if let DispatchRoutingRow::Route { lead_tier, .. } = &mut row {
          *lead_tier = lead.map(str::to_string);
      }
      row
  }
  ```
- `dates_format_as_utc_days` (REPLACES `sweep_bounds_and_dates`): only the `format_date(0) == "1970-01-01"`, `format_date(1_700_000_000) == "2023-11-14"` and `today_utc()` length/dash asserts.
- `plan_step_texts_parse_steps_and_continuations` (REPLACES `history_corpus_parses_plan_steps_and_review_tasks`): same `plan` string and the two `steps` asserts only.
- Keep verbatim: `outcome_cases_join_route_text_with_labels`, `proven_cases_take_last_real_label_per_worker`, `proven_cases_ignore_label_imports_and_escalate`, `proven_cases_convert_legacy_ids`.
- NEW `proven_cases_carry_the_lead_tier`. Rows:
  - `led_route_row("a","alpha",Some("high"))`, `outcome_row("a",Some("routine"))`;
  - `led_route_row("b","beta",None)`, `outcome_row("b",Some("routine"))`;
  - `led_route_row("c","gamma",Some("difficult"))`, `outcome_row("c",Some("high"))`;
  - `led_route_row("d","delta",Some("auto"))`, `outcome_row("d",Some("routine"))`.

  Map by text to `lead_tier`, then assert alpha → `Some("high")`, beta → `None`, gamma → `Some("high")` (legacy id converted), delta → `None`.
- `evaluate_proven_excludes_the_case_itself` (REWRITE): same log setup (`route_row("worker-a","alpha beta gamma",None)` + `outcome_row("worker-a",Some("routine"))`, `RouteKnn::new(getter, path)` with `TokenEmbedder`; `EmbedderGetter` imported as `mnemo::EmbedderGetter`, `RouteKnn` as `mnemo::RouteKnn`). Call `evaluate_proven(&cases, &knn, four(), 1).await`. Assert:
  - `cases == 1`, `skipped == 0`, `by_expected["routine"] == 1`;
  - `knn.indexed_rows().await == 1`;
  - every `knn_sweep` row has `answered == 0` and `correct == 0`;
  - `knn_at_default_share.answered == 0`;
  - `knn.classify(&cases[0].text, four(), 1).await.is_some()` (without the exclusion it answers);
  - the lead (route_row's lead tier is "routine"): `lead.answered == 1`, `lead.correct == 1`, `(lead.exact - 1.0).abs() < 1e-9`;
  - `serde_json::to_value(&report)` succeeds and has keys `"knn_at_default_share"` and `"lead"`.
- NEW `evaluate_proven_counts_a_neighbours_vote`: log = `route_row("a","alpha beta gamma",None)`, `outcome_row("a",Some("routine"))`, `route_row("b","alpha beta delta",None)`, `outcome_row("b",Some("routine"))`; `cases = proven_cases(&rows)` (2 cases); `evaluate_proven(&cases,&knn,four(),1)`. Assert `knn_at_default_share.answered == 2` and `.correct == 2`, and the sweep row with `min_share == 0.5` has `answered == 2`. (Each case excludes itself; the other worker votes routine with share 1.0. `vote_excluding` has no similarity cut-off.)
- NEW `evaluate_proven_scores_the_lead_tier`: log = `led_route_row("a","alpha",Some("medium"))` + `outcome_row("a",Some("routine"))`, `led_route_row("c","gamma",Some("high"))` + `outcome_row("c",Some("high"))`, `led_route_row("b","beta",None)` + `outcome_row("b",Some("routine"))`. Use `min_rows = 30` so the kNN floor is not met. Assert:
  - `lead.answered == 2`, `lead.correct == 1`;
  - `(lead.exact - 0.5).abs() < 1e-9`;
  - `(lead.within_one - 1.0).abs() < 1e-9` (medium is one rung from routine);
  - `knn_at_default_share.answered == 0`.
- DELETE every other test: `eval_table_picks_the_lowest_threshold_at_90_percent`, `hand_set_has_at_least_ten_per_label_and_three_vague`, `parse_hand_set_rejects_an_unknown_tier`, `two_label_run_folds_the_missing_rungs`, `report_lists_misses_at_the_default_gate`, `eval_record_uses_the_suggested_gate`, `first_prompt_twins_are_plain_language`, `classify_corpus_scores_the_top_probability`, `report_with_knn_keeps_the_laya_table_and_attaches_the_overlay`, `evaluate_knn_reports_laya_only_when_the_overlay_is_cold`, `run_check_reports_progress_and_builds_a_record`, `run_check_gives_up_on_a_dead_classifier`, `run_check_fails_when_most_answers_are_unusable`, `needs_check_compares_the_fingerprint`, `eval_fingerprint_changes_with_the_stamp`, `apply_suggested_gates_keeps_a_gate_with_no_suggestion`, `check_summary_words_the_shares`, `eval_record_round_trips_at_a_path`.

### 2. Delete `src-tauri/tests/fixtures/route_eval.jsonl`
Before deleting, run `git grep -n "route_eval.jsonl" -- src src-tauri scripts .github`. The only hit must be the deleted `include_str!`.

### 3. Rewrite `mnemo2-app/examples/mnemo2_route_eval.rs`
Keep the header and `#![deny(warnings)]`. New doc:
```
//! `mnemo2_route_eval` — the routing hint's honest measurement (plans
//! d4d7605c, d834ee41): on the dispatch log's REAL proven tiers only, it
//! scores the kNN overlay leave-one-out (each case excluded from its own vote,
//! swept over `min_share`) and the lead's own recorded tier. The overlay uses
//! the app's configured embedder over the real routing log, so its vectors
//! are the ones dispatch computes. Nothing is written.
//!
//! `--proven` is the only mode and is accepted for old command lines;
//! `--json` prints the report as JSON.
//!
//! Run with `cargo run -p mnemo2-app --example mnemo2_route_eval -- --proven`.
```
Imports:
```rust
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use mnemo::config::{self, Config};
use mnemo::memory::EmbedderStatus;
use mnemo::provider::client_factory::build_embedder;
use mnemo::EmbedderGetter;
use mnemo::OfferedLabels;
use mnemo::RouteKnn;

use mnemo_app::mnemo2::dispatch_routing::{self, DispatchRoutingRow};
use mnemo_app::mnemo2::route_eval;
```
- `const USAGE: &str = "usage: mnemo2_route_eval [--proven] [--json]\n\n  --proven     score the kNN routing hint (leave-one-out) and the lead's own\n               tier on the dispatch log's proven tiers (the only mode)\n  --json       print the report as JSON instead of the tables\n  -h, --help   show this text";`
- `struct Flags { json: bool, help: bool }` (each field with a doc line).
- `fn parse_flags(args: impl Iterator<Item = String>) -> Result<Flags, String>`: `"--proven" => {}`, `"--json" => flags.json = true`, `"-h" | "--help" => flags.help = true`, anything else gives `Err(format!("unknown flag '{other}'\n{USAGE}"))`.
- `main()`: copy verbatim.
- `read_log_rows()`, `percent()`, `print_tier_score()`: copy verbatim.
- `async fn run() -> Result<(), String>`:
  - parse flags; on `help`, print USAGE and return Ok;
  - `let cases = route_eval::proven_cases(&read_log_rows());`, with the same empty-log error text as today;
  - `let config_dir = config::resolve_config_dir(None);`, then build the embedder and the bundled-model check exactly as in today's `run_proven` (copy verbatim);
  - `let knn = RouteKnn::new(getter, dispatch_routing::dispatch_routing_log_path());`
  - `let settings = dispatch_routing::load_routing_settings(&config_dir);`
  - `let offered = OfferedLabels { trivial: true, routine: true, involved: true, hard: true };`
  - if not json: `println!("scoring {} proven cases", cases.len());`
  - `let report = route_eval::evaluate_proven(&cases, &knn, offered, settings.knn_min_rows).await;`
  - json: print `serde_json::to_string_pretty(&report)`; else `print_proven(&report, &model_id, settings.knn_min_rows)`.
- `fn print_proven(report: &route_eval::ProvenReport, model_id: &str, min_rows: usize)`, in this order:
  - the cases line and the per-tier table (copy);
  - the kNN header and sweep table (copy);
  - `println!("\nkNN at the shipped min_share {:.2}:", dispatch_routing::RoutingSettings::default().knn_min_share);` then `print_tier_score("kNN routing hint", &report.knn_at_default_share, report.cases);`
  - `print_tier_score("lead's own tier", &report.lead, report.cases);`
  - the imported-neighbours line (copy).
  - No Laya lines.
- Delete: `api_key_from_env`, `resolve_classifier_target`, `corpus`, `read_markdown_dir`, `first_line`, `print_report`, `run_proven`, every `LayaClassifier`/`ClassifierStatus` use, `Duration`, `Path`.
- Tests (`#[cfg(test)] mod tests { use super::*; ... }`):
  - `parse_flags_takes_proven_json_and_help`: `parse_flags(["--proven","--json"])` gives `json == true` and `help == false`; `parse_flags(["-h"])` gives `help == true`; `parse_flags([])` succeeds. Build the iterator from `Vec<String>` via `.into_iter()`.
  - `parse_flags_rejects_the_removed_classifier_flags`: for each of `"--laya-url"`, `"--api-key-env"`, `"--model"`, `"--history"`, `"--first-prompt"`, `parse_flags(vec![flag.to_string()].into_iter())` is `Err`, and the error contains "unknown flag".

### 4. `mnemo2-app/Cargo.toml`
In the `[[example]] name = "mnemo2_route_eval"` block, change only the comment "Its pure flag/Settings resolution carries unit tests; run them with the workspace tests." to "Its flag parsing carries unit tests; run them with the workspace tests." Keep `test = true`.

### 5. `mod.rs`
Replace the doc above `pub mod route_eval;` with: `/// The routing eval's core (the dispatch log's proven cases and the kNN / lead-tier report) — used by the mnemo2-app package's mnemo2_route_eval example.`

Traps:
- `#![deny(warnings)]` is on both the lib and the example: private helpers left without a caller (e.g. `is_offered_label` if you removed `fold_label`'s caller) fail the build. Keep exactly the keep-list above, which is self-consistent.
- tests/boundary.rs scans `mnemo2-app/examples` too: use only bare `mnemo::X`, `mnemo::config::…`, `mnemo::memory::…`, `mnemo::provider::…` paths there, never `mnemo::agent::…`. In the lib tests use `mnemo::EmbedderGetter` / `mnemo::RouteKnn` (crate-root re-exports), not `mnemo::agent::failure_triage_knn::EmbedderGetter`.
- `--features mnemo2` is needed for `-p mnemo-app` test runs.
- Tests write only to tempdirs; never call `dispatch_routing::dispatch_routing_log_path()` in a test.
- `mnemo2_memory_eval.rs` imports `route_eval::today_utc`: keep it `pub`.

Done checklist:
- [ ] `cargo build --workspace`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib route_eval`
- [ ] `cargo test -p mnemo2-app --example mnemo2_route_eval`
- [ ] `cargo build -p mnemo2-app --examples`
- [ ] `cargo test --workspace --no-fail-fast`
- [ ] `cargo clippy --workspace --all-targets` (zero warnings)
- [ ] `cargo test --test boundary`
- [ ] `git grep -n -E "Classifier|HAND_SET_JSONL|EvalRecord|route_eval_path|laya-url|api-key-env" -- src-tauri/src/mnemo2/route_eval.rs src-tauri/mnemo2-app/examples` returns nothing

Don't touch: `src/` (kernel), `mnemo2/src`, `route_labels.rs`, `memory_eval.rs`, `mnemo2_memory_eval.rs`, `tests/fixtures/memory_eval.jsonl`, `routing_settings.rs`, `dispatch_routing.rs`, `runtime.rs`, `team*`.

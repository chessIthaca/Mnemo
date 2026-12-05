**S4 — Dispatch becomes kNN-only: the lead's tier runs, auto takes a cleared kNN vote or the fallback, and every dispatch is logged (plan d834ee41 step 1, part 4 of 5)**

Tool rule: use Mnemo's search / search_read to find code, graph_context and graph_impact before deleting or renaming any symbol (fix every caller in this sub-step), and memory_search for earlier decisions. Fall back to grep only for exact-string checks.

Intent: Remove the Laya classifier from dispatch.
- `classify_dispatch` consults only the kNN overlay.
- An explicit tier or model always runs as given.
- `tier:"auto"` (in any mode), or no tier in Auto mode, runs on the cleared kNN tier, else on the fallback tier. There are no refusals.
- Off mode now records routing and writes the route row.
- The background classification, the Laya bypass notice, the routing permit and the startup grace go away.
- The dispatch answer shows a single `Routing hint:` line only when a cleared hint disagrees with the lead and the mode is not Off.

Assumes S1-S3 are merged: no drift check, `WorkerRouting.hint_tier`, and record-based gates. This sub-step is large; follow it literally.

Tools: use Mnemo's tools before Grep, Glob or Bash grep. Run `graph_impact` on `classify_dispatch`, `PendingClassification`, `RoutedDispatch`, `dispatch_request`, `dispatch_result`, `dispatch_routing_line`, `ROUTING_STARTUP_GRACE` and `routing_permit` before you delete or change them. Use `search` (literal) for "Laya" strings and `memory_search` for earlier decisions. Fall back to Grep only for exact-string checks. Line numbers are from the base commit.

Files and edits:

1. src-tauri/src/mnemo2/dispatch_routing.rs
   - Imports (line 45): `use mnemo::memory::classifier::Question;`. Drop `Answer` and `Classifier`; `routing_question` stays pub until step 3.
   - `KNN_OVERLAY_BUDGET` (500 ms) stays. Its doc becomes: "The most time one dispatch gives the kNN query embedding and vote; the index build runs in the background and is never awaited."
   - `DispatchRoutingDecision` docs: `source` is always "knn"; `cleared` means share >= knn_min_share; `confidence` is the vote share.
   - Replace `classify_dispatch` (223-289) with:
     ```rust
     /// The routing hint for one dispatch's text (`routing_text`'s output): the
     /// kNN vote over past outcomes. `None` when fewer than two labels are
     /// offered, the overlay is cold (< knn_min_rows real labels), the embedder
     /// gives no signal, or the vote misses the 500 ms budget. An under-gate
     /// vote is `Some` with `cleared: false` (logged as a near-miss).
     pub async fn classify_dispatch(
         knn: &RouteKnn,
         text: &str,
         offered: route_question::OfferedLabels,
         cfg: &RoutingSettings,
     ) -> Option<DispatchRoutingDecision> {
         if offered.count() < 2 {
             return None;
         }
         let vote = tokio::time::timeout(KNN_OVERLAY_BUDGET, knn.classify(text, offered, cfg.knn_min_rows))
             .await
             .ok()
             .flatten()?;
         let label = label_for_tier(&vote.tier)?;
         let probabilities = vote
             .probabilities
             .iter()
             .filter_map(|(tier, share)| label_for_tier(tier).map(|label| (label.to_string(), *share)))
             .collect();
         Some(DispatchRoutingDecision {
             label: label.to_string(),
             tier: label_tier(label),
             confidence: vote.share,
             probabilities,
             cleared: vote.share >= cfg.knn_min_share,
             source: "knn",
             knn_label: Some(label.to_string()),
             knn_share: Some(vote.share),
             knn_k: Some(vote.k),
         })
     }
     ```
   - Docs on `DispatchRoutingRow::Route`:
     - `skip` (about 574-576): "`too_short` or `one_tier`; older rows may say `offline` or `fix_downshift_*`".
     - `source` (577-581): "`knn` when the hint voted; older rows may say `laya`".
     - Field types do not change.
   - Tests module (from 886):
     - Delete `StubClassifier` (895-929) and `choice()` (931). Drop `Mutex` from `use std::sync::{Arc, Mutex}`.
     - Delete `confidence_at_the_threshold_clears`, `the_gate_reads_the_top_probability_not_the_margin`, `unknown_label_never_clears`, `no_answer_is_none` and `classify_dispatch_hands_the_capped_text_to_the_classifier`.
     - `one_enabled_tier_asks_nothing` becomes `one_enabled_tier_has_no_hint`. It keeps `routing_question(tiers).is_none()` and asserts `classify_dispatch(&knn, "alpha beta gamma", tiers.offered(), &RoutingSettings::default()).await.is_none()` on an `overlay(dir, Arc::new(TokenEmbedder::new()))`. Move the test below the TokenEmbedder helpers if needed.
     - `involved_maps_to_medium_and_escalate_is_never_a_pick` becomes `involved_maps_to_medium_and_escalate_is_never_a_label`, keeping only the two `label_tier` asserts. Make it `#[test]` if it no longer awaits.
     - kNN tests, renamed so no name mentions Laya. The calls become `classify_dispatch(&knn, text, all_enabled().offered(), &cfg)`.
       - `knn_cold_start_defers_to_laya` becomes `knn_cold_start_gives_no_hint`: the result is None.
       - `knn_consistent_rows_answer_before_laya` becomes `knn_consistent_rows_give_a_cleared_hint`: keep the source, label, tier, cleared, knn_k and share asserts; drop the stub.
       - `knn_tie_under_the_share_gate_falls_back_to_laya` becomes `knn_tie_under_the_share_gate_is_an_uncleared_hint`: Some, `!cleared`, `confidence < 0.80`, source "knn".
       - `knn_embedder_failure_falls_back_to_laya` becomes `knn_embedder_failure_gives_no_hint`: None.
       - `a_slow_overlay_build_never_starves_laya_and_finishes_in_the_background` becomes `a_slow_overlay_build_never_blocks_dispatch_and_finishes_in_the_background`. The first call returns inside 3 s with None (cold). After the existing sleep and `indexed_rows() == 30`, the second call is a cleared "knn" decision, as today.
     - Keep every other test unchanged: settings, rows, round-trips, outcome rules, `routing_question_uses_the_kernel_question` and `gates_follow_the_label_count`.

2. src-tauri/src/mnemo2/team/routing.rs
   - Delete `ROUTING_STARTUP_GRACE` and `ROUTING_ATTEMPT_TIMEOUT` (31-37).
   - `RoutedDispatch` (54-73): delete the `pending` and `error` fields.
   - Delete `PendingClassification` (75-110).
   - `TierChanges`: delete the `bypass_noticed` field and `first_bypass_notice`. Delete `notice_laya_bypass` (about 688-705) and `spawn_pending_classification` (about 1296-1429).
   - `route_knn()` doc: "The live dispatch-routing kNN overlay (the routing hint)."
   - `reload_routing_settings` doc: drop the Laya page wording.
   - Rewrite `route_implementation_dispatch` (936-1294) as below. Keep the escalate refusal and the `tier_required` block exactly as they are, and delete the auto refusal and the Off short-circuit.
     ```rust
     let settings = self.routing.read().unwrap_or_else(|e| e.into_inner()).clone();
     let requested_tier = request.tier.as_deref();
     // [unchanged: escalate-rung refusal for LeadTool]
     // [unchanged: tier_required when no tier, no model, mode != Auto, LeadTool]
     let explicit_tier = requested_tier.filter(|tier| *tier != "auto");
     let has_explicit_choice = explicit_tier.is_some() || request.model.is_some();
     // auto: tier "auto" in any mode, or no tier and no model in Auto mode.
     let wants_auto = !has_explicit_choice
         && (requested_tier == Some("auto") || settings.mode == RoutingMode::Auto);
     let enabled = self.enabled_routing_tiers();
     let text = routing_text(step_text, brief)
         .filter(|text| text.split_whitespace().count() >= settings.min_words);
     let (decision, skip_reason): (Option<DispatchRoutingDecision>, Option<&'static str>) =
         match (&text, self.route_knn.as_deref()) {
             (None, _) => (None, Some("too_short")),
             (Some(_), _) if enabled.offered().count() < 2 => (None, Some("one_tier")),
             (Some(text), Some(knn)) => (classify_dispatch(knn, text, enabled.offered(), &settings).await, None),
             (Some(_), None) => (None, None),
         };
     let cleared_tier = decision.as_ref().filter(|d| d.cleared).and_then(|d| d.tier);
     // No cleared hint: high-stakes auto work falls back to high, not fallback_tier.
     let high_stakes = cleared_tier.is_none()
         && (request.review_risk.as_deref() == Some("high")
             || request.plan.as_ref().is_some_and(|plan| {
                 self.board().and_then(|board| board.get(&plan.plan_id).ok())
                     .is_some_and(|plan| plan.kind == "bug_fixing")
             }));
     let fallback_tier = if high_stakes { "high".to_string() } else { settings.fallback_tier.clone() };
     let (chosen_model, chosen_tier, settled_tier, routed_by): (Option<String>, Option<String>, Option<String>, &'static str) =
         if has_explicit_choice {
             let (model, tier) = self.lead_choice_with_tier(explicit_tier, request.model.clone())?;
             let lead_tier = if request.model.is_some() { tier.clone() } else { explicit_tier.map(str::to_string) };
             let by = if cleared_tier.is_some() && cleared_tier.map(str::to_string) != lead_tier { "lead_override" } else { "lead" };
             (model, tier, explicit_tier.map(str::to_string), by)
         } else if !wants_auto || self.tiered_models().is_empty() {
             (self.lead_model_choice(None, None)?, None, None, "lead")
         } else if let Some(tier) = cleared_tier {
             let (ran, choice) = self.resolve_tier_choice(tier)?;
             (Some(choice.spec), Some(ran), Some(tier.to_string()), "knn")
         } else {
             let (ran, choice) = self.resolve_tier_choice(&fallback_tier)?;
             (Some(choice.spec), Some(ran), Some(fallback_tier.clone()), "fallback")
         };
     let reasoning_effort = /* unchanged: request.reasoning_effort or chosen_tier's rung effort */;
     let routing = WorkerRouting {
         hint_tier: decision.as_ref().and_then(|d| d.tier).map(str::to_string),
         confidence: decision.as_ref().map(|d| d.confidence),
         cleared: decision.as_ref().is_some_and(|d| d.cleared),
         lead_tier: match routed_by {
             "knn" => None,
             "fallback" => Some(fallback_tier.clone()),
             _ => explicit_tier.map(str::to_string).or_else(|| chosen_tier.clone()),
         },
         routed_by: routed_by.to_string(),
         ran_tier: chosen_tier.clone(),
         nudged: None,
     };
     // one Route row (always), plus a LeadOverride row when routed_by == "lead_override":
     //   dispatch_route_row(ts, worker_id, plan_id, step, settings.mode, decision.as_ref(), skip_reason,
     //       routing.hint_tier.as_deref(), routing.cleared, routing.lead_tier.as_deref(),
     //       chosen_tier.as_deref(), chosen_model.as_deref(), text.as_deref().unwrap_or_default(), &settings)
     //   dispatch_lead_override_row(ts, .., cleared_tier (the hint), chosen_tier.as_deref(),
     //       explicit_tier filtered to != chosen_tier (as today), decision confidence)
     Ok(RoutedDispatch {
         model: chosen_model, tier: chosen_tier, reasoning_effort, routing: Some(routing), rows,
         claude_agent: self.claude_agent_dispatch(request, settled_tier.as_deref()),
     })
     ```
     Rules that come with this code:
     - `settled_tier` is the tier before fold-down: the explicit tier, the hint tier or the fallback tier. It is None on the default-model path. Fold-down still happens inside `resolve_tier_choice` and `lead_choice_with_tier`.
     - With no kNN (`route_knn` None) and enough text, `skip` is None and `source` is None. The "offline" skip is never written again.
   - `tier_guidance`, the auto line (about 1566-1571): drop the `if matches!(mode, Suggest | Auto)` wrapper and always push exactly this string, which is fixed by the plan's 2026-12-02 decision (the frontend preview uses the same text):
     `"auto - pick from similar finished steps, else the fallback tier (never escalate)"`
   - Imports: the compiler decides, so remove what it reports as unused. `HashSet`, `TEAM_NOTICE_PREFIX`, `EnabledTiers`, `RouteKnn` and `RoutingSettings` may or may not become unused. `classify_dispatch`, `routing_text` and `DispatchRoutingDecision` stay.

3. src-tauri/src/mnemo2/team/dispatch.rs
   - `dispatch_route_row`: remove the `enabled: EnabledTiers` parameter. Set `threshold: settings.knn_min_share` always, and keep `#[allow(clippy::too_many_arguments)]`. Its doc becomes "The `Route` row for one dispatch". Drop the `threshold_for` and `EnabledTiers` imports if they are unused.
   - Doc of `dispatch_lead_override_row`: "an explicit choice that differs from a cleared routing hint". The row field stays `laya_tier`.
   - `dispatch_result(result: Result<(WorkerRecord, bool), String>, action, mode, fold_request, explicit_model, warnings)`:
     - The match arm becomes `Ok((worker, reused))`.
     - The `requested` lookup becomes `if routing.routed_by == "knn" || routing.routed_by == "laya" { routing.hint_tier.as_deref() } else { routing.lead_tier.as_deref() }`.
     - It calls `dispatch_routing_line(mode, routing)`.
   - Replace `dispatch_routing_line` (343-427):
     ```rust
     /// The one routing line of a dispatch answer, if any: what tier auto ran
     /// on (every mode), or the routing hint when a cleared kNN vote disagreed
     /// with the lead's explicit choice (hidden in mode off).
     pub(super) fn dispatch_routing_line(mode: RoutingMode, routing: Option<&WorkerRouting>) -> Option<String> {
         let routing = routing?;
         let ran = routing.ran_tier.as_deref();
         match routing.routed_by.as_str() {
             "knn" => Some(format!(
                 "Tier auto: ran on {} (learned from past work, share {:.2}).",
                 ran.or(routing.hint_tier.as_deref()).unwrap_or("unknown"),
                 routing.confidence.unwrap_or(0.0)
             )),
             "fallback" => Some(format!(
                 "Tier auto: no clear routing hint; ran on the {} tier (fallback).",
                 ran.or(routing.lead_tier.as_deref()).unwrap_or("fallback")
             )),
             "lead_override" if mode != RoutingMode::Off => Some(format!(
                 "Routing hint: past similar steps finished at {} (share {:.2}); you chose {}.",
                 routing.hint_tier.as_deref().unwrap_or("unknown"),
                 routing.confidence.unwrap_or(0.0),
                 routing.lead_tier.as_deref().or(ran).unwrap_or("a custom model")
             )),
             _ => None,
         }
     }
     ```
     Legacy "laya" records produce no line.
   - Change the triple to a pair everywhere:
     - `dispatch_request` and `dispatch_request_on` return `Result<(WorkerRecord, bool), String>`, and the board signal check is `matches!(result, Ok((_, false)))`.
     - `dispatch_on_plan` uses `.map(|(worker, reused)| (worker, reused))`, or drops the map.
     - `dispatch_with_id` and `dispatch_task` use `.map(|(worker, _)| worker)`.
     - `dispatch_locked` returns a pair. Its `(worker, true, false)` and `Ok((existing, true, false))` become `(worker, true)` and `Ok((existing, true))`.
     - Delete `routing_error` and `routing_pending` from the destructuring tuple (about 842-865), delete the `if let Some(error) = routing_error { ...append rows...; return Err(error); }` block, delete `pending_spawned` and the `if let Some(pending) = routing_pending {...}` block (about 948-954), and end with `result.map(|worker| (worker, false))`.
     - Update the doc comment of `dispatch_request` (no "deferred classification").

4. src-tauri/src/mnemo2/team.rs
   - Delete the `TeamRuntime` field `classifier` (about 498) and the field `routing_permit` with its doc (about 502-503), plus their initializers (`classifier: options.classifier` and `routing_permit: Arc::new(...)` at about 867 and 869).
   - KEEP `TeamRuntimeOptions.classifier` (pub, about 395-396) and `use mnemo::memory::classifier::ClassifierSlot;`. Step 3 removes them. The options field is simply not read any more; it is pub, so there is no warning.
   - Delete the test hooks `set_classifier_for_test` and `classifier_slot_for_test` (about 1776-1786).
   - Comment at about 816-817: "...so the overlay is absent and dispatches get no routing hint."

5. src-tauri/src/mnemo2/team/lead_tools.rs
   - Imports line 34: `use super::routing::tier_ids;`.
   - Tier descriptions (61-71): merge the Off arm and the `_` arm into one Required arm, and keep the Auto arm Optional. Both texts read:
     - `"Required: choose the cheapest tier that fits the step (a step with a complete spec fits routine or trivial, even across files), or auto to use the tier similar finished steps needed (else the fallback tier); the worker runs on that tier's first available model; an empty tier folds down.\n{text}"`
     - The Auto arm uses the same text, starting with "Optional:".
     - The `(None, _)` arm is unchanged.
   - `tier_names`: always `tier_names.push("auto");` (drop the mode check).
   - `dispatch_required` (112-115) is unchanged: tier stays required unless the mode is Auto.
   - Audit tier description (86): "Audits are never routed by the routing hint; ..." (drop "Laya or kNN").
   - team_dispatch handler:
     - Comment at about 702 becomes `// Read before the dispatch.`
     - `.and_then(|(worker, _)| self.withhold_unlinked_session(worker))`.
   - Audit dispatch (about 795-797): delete the `.map(|(worker, reused)| (worker, reused, false))` line and its comment.
   - `team_dispatch_timeout_ms` (1519-1532):
     ```rust
     /// team_dispatch's tool timeout: provisioning the worktree and starting
     /// the session, with the old routing budget kept as headroom.
     pub(super) fn team_dispatch_timeout_ms() -> u64 {
         48_000
     }
     ```
     Delete `DISPATCH_WORK_MARGIN`. `Duration` is still used at about line 527. Keep the misplaced `worker_status_view` doc comment above `worker_status_view`.

6. src-tauri/src/mnemo2/team/tests.rs — fixture conversion. The goal is that most call sites compile unchanged.
   - Line 26 import: keep `dispatch_result` and `dispatch_routing_line`.
   - Delete `StubDispatchClassifier` (about 6234-6350) and the `RoutingFixture.classifier` field (6358).
   - Add near the fixtures:
     ```rust
     /// A kNN overlay seeded with 30 labelled steps all finishing at `tier`
     /// (share 1.00 for any text), or an empty one for `None` (cold: no hint).
     /// The seed log is its own file, so `fixture.rows()` never sees it.
     async fn seeded_route_knn(dir: &std::path::Path, tier: Option<&str>) -> std::sync::Arc<mnemo::RouteKnn> {
         let path = dir.join("knn_seed.jsonl");
         if let Some(tier) = tier {
             let mut text = String::new();
             for i in 0..30 {
                 text.push_str(&serde_json::json!({"event":"route","worker_id":format!("seed{i}"),"text":format!("Seeded step {i}: implement the routing behavior and verify it")}).to_string());
                 text.push('\n');
                 text.push_str(&serde_json::json!({"event":"outcome","worker_id":format!("seed{i}"),"label":tier}).to_string());
                 text.push('\n');
             }
             std::fs::write(&path, text).expect("seed the kNN log");
         }
         let embedder: std::sync::Arc<dyn mnemo::memory::Embedder> = std::sync::Arc::new(mnemo::memory::HashEmbedder::new());
         let getter: mnemo::EmbedderGetter = std::sync::Arc::new(move || embedder.clone());
         let knn = std::sync::Arc::new(mnemo::RouteKnn::new(getter, path));
         knn.indexed_rows().await;
         knn
     }
     ```
   - Replace `routing_answer` (6437):
     ```rust
     /// The tier the seeded kNN hint votes for (the label's ladder tier); the
     /// share is always 1.00, so `_confidence` is ignored.
     fn routing_answer(label: &str, _confidence: f64) -> Option<&'static str> {
         crate::mnemo2::dispatch_routing::label_tier(label)
     }
     ```
   - Fixture signatures:
     - `routing_fixture(mode, hint: Option<&'static str>, install_knn: bool)`
     - `routing_fixture_with(settings, hint, install_knn)`, without `delay`
     - `routing_fixture_on(git, settings, hint, install_knn)`, without `delay`

     Inside: `if install_knn { team.route_knn = Some(seeded_route_knn(config.path(), hint).await); }`, replacing the classifier install. The tests module is a child of `team`, so private fields are visible. Remove `delay` arguments at their call sites (7 + 4).
   - Nudge fixtures:
     - `nudge_fixture_with(settings, hint: Option<&'static str>, responses)` drops `delay` (11 call sites) and calls `nudge_fixture_on(TestGit::fake(), settings, NUDGE_STEP_TEXT, hint, responses)`.
     - Delete `nudge_fixture_with_classifier`.
     - `nudge_fixture_on(git, settings, step_text, hint, responses)`: `if hint.is_some() { team.route_knn = Some(seeded_route_knn(config.path(), hint).await); }`, then drop the classifier lines.
     - `nudge_fixture_real` passes `routing_answer(LABEL_ROUTINE, 0.62)`.
   - Agent fixtures `agent_fixture`, `agent_fixture_with_settings`, `agent_fixture_on` and `agent_fixture_real`: change `answer: Option<Answer>` to `hint: Option<&'static str>`, and rename `install_classifier` to `install_knn`, with the same install line.
   - Replace `wait_laya_label` (6578) with an immediate read, because the label is no longer deferred:
     ```rust
     async fn routing_of(team: &TeamRuntime, worker_id: &str) -> WorkerRouting {
         team.worker(worker_id).await.expect("worker").routing.expect("routing record")
     }
     ```
     Rename its 16 call sites. Keep `wait_route_row` and `eventually`, and update the `wait_route_row` doc (rows land when provisioning finishes).
   - Delete every `fixture.classifier.calls()` / `.texts()` assert line and every `answer_none_first` call.
   - Triple to pair: every destructure of a `dispatch_request` result becomes a pair, for example `.map(|(w, _, _)| w)` to `.map(|(w, _)| w)` and `Ok((record.clone(), false, false))` to `Ok((record.clone(), false))` at about 17292. Also every `dispatch_result(...)` input (about 17292, 18123) and every `dispatch_routing_line(mode, routing, bool)` call loses its last argument. The compiler lists them all (about 40 sites).
   - Change "Laya" strings in assertions as listed below. When you are done, no test may assert any "Laya:" output text.

   Test dispositions. Renamed tests must match their `within_budget` string.
   - 9347 `off_mode_never_asks_laya`: becomes the new test `off_mode_still_logs_route_and_outcome`.
     - Setup: `routing_fixture(Off, routing_answer(LABEL_HARD, 0.91), true)`, then `dispatch(Some("routine"))`.
     - Assert: success; the output contains neither "Routing hint" nor "Laya"; the worker's routing is `Some` with routed_by "lead", lead_tier and ran_tier "routine", and hint_tier "high" (recorded but hidden).
     - Assert: `rows[0]` is `Route { skip: None, cleared: true, .. }` with a non-empty `text`, and a `LeadOverride` row follows.
     - Then `wait_worker_settled`, `fixture.team.stop("routingworker")`, and assert that an `Outcome` row for "routingworker" exists.
   - 9372 `shadow_logs_layas_pick_and_runs_the_lead_tier`: rename to `shadow_logs_the_hint_and_runs_the_lead_tier`.
     - Hint routine, dispatch routine.
     - Assert: no "Routing hint" line; routing hint_tier "routine", routed_by "lead", confidence `Some(1.0)`, cleared; one Route row with tier routine and ran routine.
     - Assert the status JSON `["routing"]["hint_tier"] == "routine"`.
   - 9413: rename to `explicit_tier_never_overridden_by_knn`. This is the new plan test.
     - Setup: Auto mode, hint `routing_answer(LABEL_HARD, 0.71)`, install true, then `dispatch(Some("routine"))`.
     - Assert: tier routine and model "test/scripted-average"; routing routed_by "lead_override" and hint_tier "high".
     - Assert: rows are `[Route, LeadOverride{laya_tier: Some("high"), lead_tier: "routine"}]`.
     - Assert: the output contains "Routing hint: past similar steps finished at high (share 1.00); you chose routine."
   - 9448: becomes `auto_tier_uses_knn_when_it_clears` (new plan test). Use Off mode to prove it works in every mode.
     - Setup: hint HARD, `dispatch(Some("auto"))`.
     - Assert: tier high, model "test/scripted-difficult", routed_by "knn", lead_tier None.
     - Assert: the output contains "Tier auto: ran on high (learned from past work, share 1.00)."
     - Assert: `rows[0]` is a Route with `source: Some("knn")`, cleared, skip None.
   - 9468 `suggest_auto_refuses_when_unsure`: delete.
   - 9493: becomes `auto_tier_falls_back_without_knn` (new plan test).
     - Setup: `routing_fixture(Suggest, None, false)`, `dispatch(Some("auto"))`.
     - Assert: success; tier routine; routed_by "fallback"; lead_tier "routine".
     - Assert: the output contains "Tier auto: no clear routing hint; ran on the routine tier (fallback)."
     - Assert: rows are `[Route{skip: None, source: None, ran_tier: Some("routine"), ..}]`.
   - 9518 `auto_mode_falls_back_when_unsure`: rename to `auto_mode_falls_back_when_the_hint_is_under_the_gate`.
     - Setup: `routing_fixture_with(RoutingSettings{mode: Auto, knn_min_share: 1.01, ..}, routing_answer(LABEL_HARD, 0.9), true)`, `dispatch(None, None)`.
     - Assert: tier routine, routed_by "fallback", hint_tier "high" with cleared false, and the fallback line.
     - Assert: the Route row has `cleared: false` and skip None.
   - 9550 `explicit_model_wins_in_auto_mode`: keep. Adjust only the routed_by expectation; with a cleared hint "high" and the simple model it is "lead_override".
   - Delete:
     - 9580 `slow_laya_times_out_as_offline`
     - 9618 `an_offline_laya_at_startup_is_waited_for_before_the_fallback`
     - 9653 `team_dispatch_timeout_outlasts_the_laya_startup_grace`
     - 9735 `fallback_rows_stay_out_of_routing_training`
   - 9676 `a_high_risk_dispatch_with_laya_offline_runs_on_high`: rename to `a_high_risk_auto_dispatch_without_a_hint_runs_on_high`. Drop `start_paused` and the calls assert. Use no kNN (`None, false`) and an Auto-mode `dispatch_on(plan, Some("high"))`. Expect the high tier.
   - 9705 (standard dispatch with Laya offline): rename to `a_standard_auto_dispatch_without_a_hint_runs_on_the_fallback`, with the same changes. Expect routine.
   - 9779 `an_unsure_laya_on_a_bug_fixing_plan_runs_on_high`: rename to `an_uncleared_hint_on_a_bug_fixing_plan_runs_on_high`. Use `knn_min_share: 1.01` and a hint. Expect high.
   - 9806, 9848, 9889 and 9913 (background, permit and deferred-label tests): delete. If 9848 also checks the ledger, move that part into a ledger assertion on "Hint" or drop it.
   - 9942, 10008, 10053, 10589 `failed_worker_outcome_has_no_label` and 10908: change the fixture arguments only, delete the classifier asserts, and fix the "Laya:" strings to the new lines.
   - 10653 `reused_dispatch_line_keeps_the_dispatch_time_tier`:
     - Seed hint "high" in Shadow mode and dispatch "routine".
     - The first answer has the Routing hint line with "you chose routine".
     - Reroute the worker by hand, re-dispatch the same worker id, and expect the reused answer to carry the same line (ran_tier is frozen).
   - 10707 `off_mode_model_change_logs_the_user_reroute`: remove `assert!(!fixture.log_path().exists())`. Expect `rows.len() == 2`, `rows[0]` Route and `rows[1]` UserReroute, with the same field asserts on `rows[1]`.
   - 10948 `audit_dispatch_is_never_classified`: rename to `audit_dispatch_writes_no_routing_row`. Count rows before and after the audit dispatch and assert they are equal. Drop the calls assert.
   - 11000 `schema_offers_auto_only_in_suggest_and_auto`: rename to `schema_offers_auto_in_every_mode`, and expect `true` for all four modes.
   - 11040 `tier_is_optional_only_in_auto_mode`: unchanged.
   - 11184, 11210 and 11258 (classifier timing and permit): delete.
   - 11311: change arguments; drop the classifier assert.
   - 11336 `team_status_omits_routing_when_none`: dispatch with the plan-free `fixture.team.dispatch_with_id(...)`, so there is no routing record, then assert the routing is omitted.
   - 11356 `auto_fallback_without_that_tier_folds_down`: no kNN. Expect the new fallback line naming the folded tier, and keep the `routing_note` check.
   - 11404 `racing_duplicate_dispatch_logs_one_route_row`: drop the delay and the calls asserts; one Route row still holds.
   - 11434 and 11460: drop the calls asserts. "No row" still holds, because rows are appended only after provisioning.
   - 11493 `dispatch_routing_line_truth_table`: rewrite it to two-argument calls on `WorkerRouting` literals:
     - knn → the "Tier auto: ran on high ..." line.
     - fallback → the fallback line.
     - lead_override in Shadow → the "Routing hint" line; in Off → None.
     - lead → None; legacy "laya" → None; `None` routing → None.
   - 11578: change arguments. 11602 `gated_answer_has_no_skip_reason`: use `knn_min_share: 1.01` with a hint, and expect skip None and cleared false.
   - 11626 `off_mode_schema_uses_the_ladder_without_auto`: rename to `off_mode_schema_offers_the_ladder_and_auto`.
     - The enum is `["trivial","routine","medium","high","escalate","auto"]`.
     - The description contains "\nauto - pick from similar finished steps, else the fallback tier (never escalate)".
     - Tier stays required.
   - 11671, 11965, 12045, 12075 and 12121: change fixture arguments, remove the classifier asserts, and update any "Laya:" text to the new lines.
   - Agent tests:
     - The 17452 block: change arguments.
     - 17491 `laya_auto_into_an_agent_tier_hands_it_to_the_lead`: rename to `knn_auto_into_an_agent_tier_hands_it_to_the_lead`.
     - 17536: change arguments.
     - The 18929 literal with `routed_by: "laya"` may stay as legacy data.
     - Delete 24652 `laya_label_on_an_agent_tier_notifies_the_pinned_dispatch`; it was the only `notice_laya_bypass` caller.
     - 24780: literal only.
   - Add `hint_line_only_when_knn_disagrees` (new plan test). Loop over four cases, each with its own fixture, and shut it down after each:
     - (a) Shadow, hint high, dispatch routine: exactly one occurrence of "Routing hint: past similar steps finished at high (share 1.00); you chose routine." (`output.matches("Routing hint:").count() == 1`).
     - (b) Shadow, hint routine, dispatch routine: no "Routing hint".
     - (c) Off, hint high, dispatch routine: no "Routing hint", but a LeadOverride row is logged.
     - (d) Shadow, no kNN: no "Routing hint".

7. src-tauri/src/mnemo2/runtime/tests.rs
   - Delete `struct DispatchRoutingClassifier` and its impl (679-694).
   - In `dispatch_routing_survives_a_real_worker_start`:
     - `let mut team` becomes `let team`, and the `set_classifier_for_test` lines go.
     - After the dispatch, assert `!dispatched.output.contains("Laya")`.
     - After the first arrival, read `team.worker("routingworker").await.expect(..).routing.expect(..)` directly (no wait). Assert routed_by "lead", hint_tier None and ran_tier "routine".
     - In the status JSON: `worker["routing"]["routed_by"] == "lead"` and `worker["routing"]["hint_tier"].is_null()`.
     - Assert that `std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))` contains `"event":"route"`.
   - `production_lead_open_wires_the_live_classifier_slot`: rename to `production_lead_open_loads_the_routing_settings` (fn and within_budget string). Delete the `enable_laya_in_config`, `doctor_installed_laya`, `engine`, `setup`, `engine_slot` and `team_slot` lines and the `ptr_eq` assert. Keep the `routing_settings_for_test().mode == Shadow` assert. Those helpers stay; other tests use them. (The plan gives this file to step 3, but it does not compile without these edits.)

Rules:
- An explicit tier or model is never overridden.
- `auto` never escalates: the escalate rung is never a hint tier, because it is not offered.
- Without tiers configured, auto takes the default-model path (routed_by "lead").
- With no tier in Suggest, Shadow or Off, the LeadTool path still gets the tier_required refusal and IPC still gets the default model.
- The route row is written for every dispatch_routing dispatch in every mode, after provisioning (row worker_id via `with_worker_id`), as today.
- `RoutingSettings` fields and `RoutingMode` variants do not change. `routing_question`, `threshold_for` and `EnabledTiers` stay; step 3 removes them.

Traps:
- `#![deny(warnings)]`: after the deletions, check for unused imports in routing.rs, dispatch.rs, lead_tools.rs, team.rs and both test files. Also check for unused `mut` and for test helpers left without callers (for example `eventually` if all its callers go, and `routing_answer`).
- `TeamRuntimeOptions.classifier` must stay, and so must the `ClassifierSlot` import in team.rs.
- Every renamed test needs its `within_budget` string updated; the test_budget checker fails otherwise.
- `#[tokio::test(start_paused = true)]` tests that relied on the grace window must drop `start_paused` if they no longer sleep.
- Test fixtures use `MemoryBackend::Disabled`, so `route_knn` is None unless a test installs `seeded_route_knn`.
- Keep the 30 seed rows: `knn_min_rows` defaults to 30.
- Run tests with the `mnemo2` feature.

Done:
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib -- off_mode_still_logs_route_and_outcome auto_tier_uses_knn_when_it_clears auto_tier_falls_back_without_knn explicit_tier_never_overridden_by_knn hint_line_only_when_knn_disagrees dispatch_routing_line_truth_table knn_` passes.
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib -- dispatch_routing_survives_a_real_worker_start production_lead_open_loads_the_routing_settings` passes.
- [ ] `cargo test --workspace --no-fail-fast` is green.
- [ ] `cargo clippy --workspace --all-targets` and `cargo clippy -p mnemo-app --features mnemo2 --all-targets` show 0 warnings.
- [ ] `cargo test --test boundary` passes.
- [ ] A literal search for `Laya:` in src-tauri/src/mnemo2/team and src-tauri/src/mnemo2/dispatch.rs finds nothing.
- [ ] A search for `set_classifier_for_test|classifier_slot_for_test|PendingClassification|routing_permit|notice_laya_bypass|ROUTING_STARTUP_GRACE` in src-tauri/src finds nothing.
- [ ] `git grep -il laya -- src-tauri/src` hits are justified in the commit message (laya_settings, laya_check, route_eval, runtime, laya_learnings, the LeadOverride `laya_tier` field, the serde alias, and legacy-parse tests).

Don't touch: laya_settings.rs, laya_check.rs, route_eval.rs, runtime.rs, ipc.rs, src/ (kernel), the frontend, and `RoutingSettings`/`RoutingMode` definitions. No `cargo fmt --all`.

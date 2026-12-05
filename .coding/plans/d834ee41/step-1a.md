**S1 — Remove the drift nudge and the route-fix `auto` downshift (plan d834ee41 step 1, part 1 of 5)**

Tool rule: use Mnemo's search / search_read to find code, graph_context and graph_impact before deleting or renaming any symbol (fix every caller in this sub-step), and memory_search for earlier decisions. Fall back to grep only for exact-string checks.

Intent: Remove the two classifier-only features. They are the drift check, which classified a lead or user message and nudged, and the `team_route_fix tier:"auto"` downshift. `tier:"auto"` on team_route_fix now keeps the worker's current tier. Nothing else changes yet; the dispatch-time classifier stays until S4.

Tools: use Mnemo's tools before Grep, Glob or Bash grep. Use `graph_search`, then `graph_context` or `graph_impact` on every symbol you delete to find all of its callers. Use `search` or `search_read` for strings, and `memory_search` for earlier decisions. Fall back to Grep only for exact-string checks. Line numbers are from the base commit; find code by symbol name.

Files and edits:
1. src-tauri/src/mnemo2/team/control.rs
   - In the message delivery function, near lines 320-323, delete:
     `if message_can_show_drift(&record, sender) { self.spawn_drift_check(worker_id, &text).await; }`
     and its comment line. If `text`, `sender` or `record` become unused because of this, remove only that binding or use.
   - Delete `async fn spawn_drift_check` and its doc comment (about lines 327-471).
   - Imports (lines 21-23, 35-38 and 46-49):
     - Drop `RoutingMode`, `TEXT_MAX_CHARS`, `classify_dispatch`, `claim_nudge`, `deliver_nudge`, `drift_text`, `message_can_show_drift`, `next_tier_above` and `tier_is_above`.
     - Keep `DispatchRoutingRow`, `NUDGE_STRIKE_LIMIT`, `nudge_ignored_row`, `NUDGE_LADDER`, `final_tier`, `logs_label`, `logs_routing`, `outcome_row`, `reroute_destination` and `mnemo::route_question` (used near line 1295).
     - Remove exactly what `cargo build` reports as unused. Do not guess.
2. src-tauri/src/mnemo2/team/nudge.rs
   - Delete `drift_text` (179-202) and `message_can_show_drift` (204-231).
   - `claim_nudge` (105-134): remove the `suggest: Option<&str>` parameter. `to_tier` becomes `next_tier_above(enabled, &from_tier)?.to_string()`. Update its doc comment (no "suggest" or "Laya" wording).
   - `try_strike_nudge`: the call becomes `claim_nudge(nudges.records, worker_id, enabled, nudges.settings.mode)`.
   - `deliver_nudge`, line 158: the notice text becomes
     `"worker_id={worker_id} Routing nudge: {} {detail}; consider team_resume with tier {}.{tool_errors}"`
     Only "Laya nudge" changes to "Routing nudge".
   - Update the module doc (lines 5-7) to "The routing nudges: ...", with no Laya.
   - Imports: drop `TEXT_MAX_CHARS`, `MessageSender` (it was only used by message_can_show_drift) and `tier_is_above`. Keep `RoutingMode` (claim_nudge still takes `mode` until S3).
3. src-tauri/src/mnemo2/team/review.rs
   - Delete `fn finding_is_shared_contract` (about 698-717) and `async fn classify_fix_tier` (about 719-848).
   - In `route_fix_with_tier`, near line 902: `Some("auto") => self.classify_fix_tier(&previous, &finding).await?,` becomes `Some("auto") => None,` with the comment `// auto keeps the worker's current tier (the classifier downshift is gone)`.
   - Update the doc comment of `route_fix_with_tier`: "Route a fix on its current model or an explicitly selected ladder tier; `auto` keeps the current tier."
   - Imports lines 20-28: remove `classify_dispatch`, `routing_text`, `text_sha256`, `threshold_for`, `LeadModel` and `unix_ms` only if the compiler reports them unused (all their uses were inside classify_fix_tier). Keep `DispatchRoutingRow`, `RoutingMode`, `NUDGE_LADDER`, `claim_nudge`, `deliver_nudge`, `pending_fix_downshift` and `route_fix_brief`.
   - The review nudge call near line 398 becomes `claim_nudge(&self.records, worker_id, enabled, settings.mode)`.
4. src-tauri/src/mnemo2/team/routing.rs: delete `pub(super) fn tier_is_above` (about 548-557) and its doc. Its only callers were nudge.rs and the control.rs drift check. `next_tier_above` stays.
5. src-tauri/src/mnemo2/team/lead_tools.rs, the team_route_fix description (about line 246): replace
   "Pass `tier` to run this fix round on a ladder tier, or `auto` to classify the finding; auto never steps down for high-severity findings or shared contracts."
   with
   "Pass `tier` to run this fix round on a ladder tier; `auto` (or no tier) keeps the worker's current tier."
   The enum is unchanged.
6. src-tauri/src/mnemo2/team/tests.rs
   - Line 35 import: drop `drift_text` and `message_can_show_drift`.
   - Delete the drift helpers (about 7538-7641): `drift_message`, `READ_BACK_ANSWER`, `SCOPE_MARKER`, `drift_fixture_with`, `drift_fixture_with_step`, `long_step_text`, `hard_step_nudge_fixture`, `scope_reading_nudge_fixture` and `classified_when_scope_nudges`. Keep `nudge_fixture_with_classifier`; `nudge_fixture_with` still uses it.
   - Delete these drift tests (about 8405-8965):
     - `drift_message_nudges_when_laya_reads_it_harder`
     - `drift_never_blocks_the_message`
     - `read_back_answer_draws_no_drift_nudge`
     - `route_fix_prompt_draws_no_drift_nudge`
     - `a_narrowing_message_does_not_nudge`
     - `a_message_that_adds_scope_still_nudges`
     - `a_step_without_a_recorded_laya_tier_is_classified_once`
     - `drift_text_is_step_then_message_capped`
     - `a_long_step_keeps_the_whole_message_in_the_drift_text`
     - `drift_check_skips_generated_messages_and_the_read_back_answer`

     If a deleted helper is still referenced anywhere else, the build tells you. Do not keep helpers that end up unused: `#![deny(warnings)]` turns dead test code into an error.
   - `nudges_off_disables_all_three` (about 9166): rename it to `nudges_off_disables_strike_and_review_nudges`. Rename both the fn and the `within_budget` string; the test_budget checker requires them to match. Delete its middle block, from `let calls_after_turn = fixture.classifier.calls();` through the second "nothing nudged" assert, which delivers `drift_message()`. Update the doc comment to cover two kinds (strikes, review).
   - `auto_fix_classification_never_lowers_a_high_severity_finding` (about 12249): rename to `route_fix_auto_keeps_the_current_tier` (fn and within_budget string). Body:
     - `let fixture = review_fixture(RoutingMode::Off, "protected001").await;` with no `mut`.
     - No classifier is installed.
     - Run the same review, then `route_fix_with_tier(.., Some("auto"))`.
     - Assert the tier is "high" and the model "test/scripted-difficult".
     - Assert that no `DispatchRoutingRow::Route` row has a `skip` starting with "fix_downshift".
   - Change the "Laya nudge:" expected strings at about 7694 and 7911 to "Routing nudge:".

Rules: strike and review nudges keep working as before (only the text changes). `pending_fix_downshift`, `route_fix_brief` and `settle_fix_downshift` stay: they handle an explicit cheaper tier, not the classifier. Do not touch dispatch-time routing (S4).

Traps: `#![deny(warnings)]` in src-tauri/src/lib.rs turns every unused import, fn or test helper into an error, including under `--all-targets`. The team module's `pub(super)` items get dead_code warnings. Every test you rename must have the same name in `within_budget("...")`.

Tests: no new ones. The two rewrites above prove that strikes and review stay silent with nudges off, and that auto keeps a high-tier worker on high without a downshift row.

Done:
- [ ] `cargo build -p mnemo-app --features mnemo2` compiles with zero warnings.
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib -- team::tests::nudges_off_disables_strike_and_review_nudges team::tests::route_fix_auto_keeps_the_current_tier` passes.
- [ ] `cargo test --workspace --no-fail-fast` is green.
- [ ] `cargo clippy --workspace --all-targets` and `cargo clippy -p mnemo-app --features mnemo2 --all-targets` show 0 warnings.
- [ ] `cargo test --test boundary` passes.
- [ ] A search for `spawn_drift_check|classify_fix_tier|drift_text|message_can_show_drift|Laya nudge` in src-tauri/src finds nothing except the dispatch_routing.rs doc comments at about 637 and 664, which are left alone.

Don't touch: dispatch_routing.rs, team/dispatch.rs, the routing.rs dispatch path, team.rs, record.rs, the frontend, laya_settings.rs, laya_check.rs, route_eval.rs, runtime.rs, src/ (kernel). Do not run `cargo fmt --all`.

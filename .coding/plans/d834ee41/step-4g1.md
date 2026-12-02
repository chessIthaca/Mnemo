**4g1 — Remove the failure-triage call sites (tool failures, provider errors, bad JSON)**

COMMON RULES FOR EVERY SUB-STEP (repeated in each sub-step so it stands alone)

Read these in each sub-step's "Common" paragraph:
- Find code with Mnemo's tools first: search, search_read, graph_search plus graph_context (callers) and graph_impact (blast radius of a deletion). Use memory_search for earlier decisions. Fall back to Grep only for exact-string checks.
- Line numbers were verified at commit 14293f60. Earlier sub-steps shift them, so always find code by the anchor text or function name given.
- src/lib.rs has `#![deny(warnings)]`, and it applies to test builds too. After every deletion, remove what is now unused: imports, `mut`s, private or `pub(crate)` helpers, struct fields that are never read, and test helpers.
- Never run `cargo fmt --all`. Format only the files you touch, with `rustfmt --edition 2021 <file>`, if needed.
- Tests must use temp dirs, never the real ~/.mnemo.
- The whole workspace, including src-tauri, compiles as one unit, so `cargo build --workspace --all-targets` must pass.
- Do not change any behaviour other than the removal described.

Must-keep crate-root contract, used by src-tauri:
- `mnemo::training_log_dir`
- `mnemo::EmbedderGetter`
- `mnemo::RouteKnn`
- `mnemo::text_sha256`
- `mnemo::OfferedLabels`
- `mnemo::model_routing::append_row`
- `mnemo::route_question::{Strikes, call_signature, is_steering_redirect, LABEL_TRIVIAL, LABEL_ROUTINE, LABEL_INVOLVED, LABEL_HARD, OfferedLabels, tier_for_label, label_for_tier, label_above}`
- `mnemo::shared_service::{SPAWN_LOCK_WAIT, ServiceInfo, detach, http_post_ok, kill_detached_tree, kill_service_tree, live_leases, now_ms, read_service, remove_service_if_pid, service_dir, take_lease, with_spawn_lock_wait, write_service}`
- the `skip_turn_routing` field in headless/types.rs and host/runtime.rs, and `AgentLoop::set_skip_turn_routing`
- `Setup::reload_if_changed`, `ReloadOutcome::notice()` and `ReloadOutcome::reloaded()`

Standard done checklist (each sub-step lists its own module filter):
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib <module>`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets` (no new warnings)
- `cargo test --test boundary`

Global don't-touch list, for every sub-step:
- src/agent/route_knn.rs logic
- src/agent/step_verify.rs
- complete_step's `[general.verify]` trigger
- error.rs `is_classified_skip`
- config merge_legacy_lanes and the Legacy* types
- the `~/.mnemo/laya/training/` path
- frontend/
- .coding/
- any file not listed in the sub-step

---

Intent: a tool or provider failure follows the pre-classifier path. Each failure feeds back unchanged, the retry ladder is unchanged, and there is no auto-retry or skip.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

Files and edits:
1. src/agent/dispatch.rs: delete the triage block in `complete_with_retry` (1419-1460, `if let Some(gate) = &self.failure_triage {...}`) and the import (21).
2. src/agent/turn.rs:
   - Delete the TurnState fields auto_retries_this_turn, pending_triage_rows and last_triage_class (189-203) and their inits (330-332).
   - In the abort path (1208-1223), the `classified` suffix becomes empty.
   - Delete the batch_triage decls (2443-2454), the classify block (2554-2579) and the tier-1/2 block (2581-2667).
     - `auto_retried` is always false, so delete it and its branch at ~2887.
     - Drop `mut` from `let (mut result, mut buffered)` (2543) if it is no longer needed.
   - feed_content (2901-2914) becomes `tool_content.clone()`, or use tool_content directly.
   - Delete the drain (3119-3127) and the bad-JSON triage (5609-~5690, `if let Some(gate) = &self.failure_triage`).
   - `let retry_pending = self.take_pending_lane_retry();` (~596) becomes `let retry_pending = false;`. If that makes the Retry reason dead, simplify the reason to `Default`.
3. src/agent/loop_impl.rs:
   - Delete the field pending_lane_retry (674-678) and its init (1248).
   - Delete set_pending_lane_retry (1806-1811), take_pending_lane_retry (1813-1817) and note_lane_escalation (1844-1866), after checking callers with graph_context.
4. src/agent/runtime/agent.rs:
   - Delete the import (15-17).
   - Delete the pending_triage/skip_triage logic (762-770, 792-797, 842-907; the latter collapses to `attempt += 1`, then 963-969, 975-985, 1005).
   - KEEP the `e.is_classified_skip()` arm.
   - Tests:
     - Delete `use crate::memory::classifier::{Answer, Classifier, Question};` (1992) if it is unused, and the triage section (10462-~10731).
     - KEEP ErrorProvider and terminal_note. Rewrite run_provider_failure without triage.
     - Convert `provider_site_disabled_triage_keeps_the_ladder_unchanged` into `provider_error_ladder_is_unchanged`: calls == 9, 8 retrying events, and the note contains "provider error, retries exhausted".
5. src/agent/runtime/tests.rs:
   - Triage section (15631-16489): delete FixedTriageClassifier, triage_gate, `transient_read_only...`, `mutating_tool_failure...`, `auto_retry_budget...` and `max_retries_abort_names...`.
   - KEEP FlakyMode/FlakyTool, one_call_batch, two_call_batch, text_stop, terminal_errors, tool_texts, `sequential_tool_calls_time_from_execution_not_announcement`, `not_run_synthesized_calls_never_get_execution_markers` and CountingProvider.
   - Convert `disabled_triage_keeps_the_pre_classifier_failure_path` (16365-16435) into `tool_failures_feed_back_unchanged_and_abort_at_max_retries`: drop `log`, `.with_failure_triage(...)` and the `!log.exists()` assert.
   - Bad-JSON section: delete one_bad_json_call, `bad_json_confident_permanent...` and `bad_json_below_threshold...`. KEEP the mid-run swap items (16658-17111).
   - Delete `the_pending_lane_retry_lands_on_the_live_step_at_the_gate` and `spend_rows_mark_the_failed_cycle_retry`.
   - Delete the classifier `use` lines (15641-15642) if they are now unused.

Rules:
- The behaviour equals the old "triage disabled" path byte for byte. The converted tests prove it.
- `with_failure_triage` and the field stay until 4g2, so the factory still compiles. The field may now be read nowhere: if `failure_triage` on AgentLoop warns as never-read, delete the field and its builder here, then do the factory/brain wiring removal from 4g2 in this same sub-step.

Traps:
- Keep error.rs `is_classified_skip`.
- The training-row writes for triage go; the dispatch_routing rows in src-tauri are untouched.

Tests to add: the two converted tests named above.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib agent::runtime`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, plus failure_triage*.rs (4g2) and error.rs.

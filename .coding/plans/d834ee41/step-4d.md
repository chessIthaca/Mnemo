**4d — Remove the compound reflex, step lanes, and the loop's step_verify/verify_note**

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

Intent: no Laya step-lane routing or lane escalation. complete_step still runs the `[general.verify]` checks through its own path.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

Files and edits:
1. Delete src/agent/reflex.rs and src/agent/step_lanes.rs. Delete `pub mod reflex;` (61) and `pub mod step_lanes;` (66) in src/agent/mod.rs, and fix the doc lines at 26-37.
2. src/agent/turn.rs:
   - Delete the imports at 34-35.
   - Delete `lane_target` (571-577).
   - Spend attribution (628-639): set `lane: None`; the reason is `Retry` if retry_pending, else `Default`.
   - Provider resolution (648-650): `lane_target.or(state.route...)` becomes `state.route...` (keep the route part; 4e removes it).
   - Delete `step_lane_target` (docs from 1625, fn to 1794), including its action=verify trigger at 1756.
   - Delete the verify_note drain (4383-4390, including its comment).
   - Delete test `turn_step_lane_target_returns_none_for_a_non_lane_agent` (~6549-6559).
3. src/agent/loop_impl.rs:
   - Delete the imports of reflex (18) and step_lanes (19), and step_verify (20) if it is unused.
   - Delete the fields reflex, lane_state, escalation_epoch, lane_failure, step_verify and verify_note (633-662), and their ctor inits (1240-1245).
   - Delete `with_reflex`, `reflex`, `with_step_verify`, `step_verify`, `set_verify_note` and `take_verify_note` (1729-1783).
   - In `note_lane_escalation` (1844-1866), drop the lane_failure/epoch lines. Keep `set_pending_lane_retry`; 4g1 removes it.
4. factory.rs:
   - In the import at 40, drop `reflex::ReflexHandle` and keep `StepVerifyHandle`.
   - Delete the field (364-368), init (696-699), `with_reflex` (791-801) and `set_reflex_enabled` (825-835).
   - Delete the attach block (1455-1468) entirely. `with_step_verify` sits inside the reflex if-block.
   - KEEP `fn step_verify_handle` (~1847), used at ~1884 for policy.
5. brain.rs: delete `reflex_handle` (578-590) and `.with_reflex(reflex_handle);` (1279-1284). Move the `;` to the previous chain line. rewire.rs: delete the `set_reflex_enabled` call (102-104).
6. src/agent/runtime/tests.rs lane section (19949-22155):
   - DELETE:
     - ReflexStubClassifier (19954-~20002), reflex_handle, LaneStubResolver plus its impl
     - lane_agent_with_workflow, lane_agent, run_lane_turn
     - LaneUsageResolver, `spend_rows_follow_the_enforced_lane_switch`
     - step_verify_handle (20712), `lane_verify_action_re_runs_the_checks_and_rides_the_note_on_the_tail`, `lane_verify_action_without_a_handle_stashes_no_note`, `verify_note_is_one_shot`
     - every `lane_*` test (20864-21232)
   - KEEP:
     - budget_agent, budget_workflow, run_budget_turn and all budget_* tests
     - the other spend tests
     - external_policy*, guardrails, recall_delta
     - SwapAfterCompactionProvider and `a_switch_after_an_in_turn_compaction_reports_next_request`
     - `the_pending_lane_retry_lands_on_the_live_step_at_the_gate` and `spend_rows_mark_the_failed_cycle_retry` (4g1 deletes them)

Rules:
- complete_step's `[general.verify]` trigger (src/agent/step_verify.rs plus the complete_step path) still fires exactly as before.
- Non-lane agents resolve the same provider as before.

Traps:
- Keep test-module imports that the kept tests still use, and delete the rest.
- `ReasonKind::Lane`, or similar, may become unconstructed. A pub enum variant does not warn; leave it.

Tests to add:
- `complete_step_still_runs_general_verify`: only if no existing test covers it. First search step_verify.rs tests and runtime tests for `[general.verify]`. If one exists, name it in your report instead.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib agent::`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, plus step_verify.rs and the route code (4e).

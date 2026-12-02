**4e — Remove per-turn model routing in the agent loop**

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

Intent: each turn resolves its provider by the normal chain. RouteOnce, nudges, strikes, the routed pin and the RoutingNotice event all go.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

Files and edits:
1. src/agent/turn.rs:
   - Delete `TurnRoute` and its Drop (117-160), the TurnState `route` field (263-269) and `route: None` in fresh() (~342).
   - Delete the `route_turn_start` call (476-482) and the route-counter blocks (540-541, 877-878, 1168-1169, 1205-1206, 3100-3106).
   - Delete `route_turn_start` (docs from 1248, to 1512), `spawn_drift_check` (1514-1605) and `resolve_routed_model` (1607-1623).
   - Delete the strikes block (comment at 2955 plus `if !self.is_subagent() {` 2959-3055). Keep the `is_steering_redirect` use at ~2937 if it is still needed; otherwise drop its import.
   - `resolve_iteration_provider` (~3263): drop the `route` param and call `self.resolve_turn_provider(skill_name.as_deref())`.
   - Delete tests `lane_loop` (6420-~6452) and `turn_resolve_routed_model_falls_back_to_the_agent_model` (6453-~6485).
2. src/agent/loop_impl.rs:
   - Delete `RouteOnce` (41-60), `RouteSessionState` (62-87) and `NudgeNotice` (89-105).
   - Delete the fields routed_pin (476-479), routing (624-632), route_session, strikes and last_route_tool_signature (702-707), and their inits.
   - Delete the methods:
     - with_routing_gate, route_once, route_once_with_epoch, session_routing_enabled
     - transition_to_manual_inner, transition_to_manual
     - note_manual_model_choice, record_manual_model_choice
     - routing_nudged, append_session_routing_row
     - clear_route_session, end_route_session, mark_route_once_resumed
     - claim_nudge_locked, claim_nudge, claim_and_publish_nudge, log_nudge_ignored
     - (1434-1727), plus pin_routed_provider (3130-3138) and clear_routed_pin (2906-2927)
   - `resolve_turn_provider` (2287-2342) / `resolve_turn_provider_routed` (2344-2634): remove the routed arm (2545-2576) and inline into a single `resolve_turn_provider` if the wrapper becomes trivial. Keep the non-routed result identical.
   - `note_external_model_change` (2892-2904): delete it if it only fed routing; then fix set_explicit_provider (the `let new_spec` at 3068 and the call at 3069).
   - `set_explicit_provider_internal` (3073-3128): remove the `routed` param, the routed_pin store and the `if routed {...return;}` block. Update every caller.
   - Keep `skip_turn_routing` (field, `set_skip_turn_routing`, `skip_turn_routing()`) as a no-op. Add a doc comment: "No-op since the Laya removal; kept for API compatibility."
3. src/agent/runtime/agent.rs:
   - Delete `if !messages.is_empty() { mark_route_once_resumed }` (362-366).
   - Delete the end_route_session/log_nudge_ignored calls (1311-1314) and clear_route_session/log_nudge_ignored (1965-1966).
4. src/agent/channels.rs: delete `AgentEvent::RoutingNotice` (429-436), `SerializableAgentEvent::RoutingNotice` (834-842) and the conversion arm (1185-1191).
5. src-tauri: delete the `SerializableAgentEvent::RoutingNotice` match arms in src-tauri/src/mnemo2/runtime.rs (~2028) and src-tauri/src/mnemo2/team/pump.rs (~1636). Delete any now-unused imports or helpers there.
6. factory.rs: delete the `RoutingGate` import (77), field (358-363), init (695), `with_routing_gate` (787-797) and the attach (1446-1453). brain.rs: delete `routing_gate` (571-576) and `.with_routing_gate(routing_gate)` (1274-1278); keep the chain's `;` valid.
7. src/agent/runtime/tests.rs routing section (17112-19948):
   - KEEP:
     - `use crate::agent::TurnOutcome;` (17113)
     - RoutedProvider plus its impl (17367-17405), routed_provider (17407-17415)
     - `failed_tool_result_is_serialized_for_the_provider_as_an_error` (19823)
     - `hard_stop_synthesis_marks_not_run_results_as_errors` (19900)
   - DELETE everything else in that range, including `use crate::agent::model_routing;` (17112) and endpoint_routed_provider.
   - Helpers outside the range must stay: text_stop, tool_texts, SwapTargetProvider, take_model_changed, one_call_batch.
   - If RoutedProvider becomes unused after the deletion, delete it too.

Rules:
- With `[general.laya] routing` off (the default and only real state), provider resolution is byte-identical. Verify by keeping all model_resolver and spend tests green.
- Manual model changes still emit the same model-changed events.

Traps:
- The workspace compiles as one unit, so the two src-tauri arms must be removed in this same sub-step.
- RouteSessionState feeds dispatch_routing in src-tauri only through `mnemo::model_routing::append_row`. Check with graph_impact that nothing in src-tauri calls the deleted loop methods.
- model_routing.rs keeps compiling: RoutingGate/RoutingPolicy are still defined there until 4f.

Tests to add:
- `turn_resolves_the_normal_chain_with_skip_turn_routing_set`, in runtime tests. A loop with `set_skip_turn_routing(true)` and one with false both pick the same provider.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib agent::`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, plus model_routing.rs and model_resolver.rs (4f), and failure triage (4g).

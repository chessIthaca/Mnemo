**4f — Delete model_routing.rs, the resolver's routing hooks, and the classifier half of route_question.rs**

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

Intent: no routing policy exists. route_question.rs keeps only the label, tier and strike helpers that src-tauri uses.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

PRECONDITION:
- Search src-tauri for each of: `route_question(`, `answer_confidence`, `DEFAULT_MIN_CONFIDENCE`, `default_min_confidence`, `Classifier`, `Answer`.
- If src-tauri still uses route_question()/answer_confidence/Classifier, STOP and report.
- If it uses only DEFAULT_MIN_CONFIDENCE_*/default_min_confidence, keep those two items.

Files and edits:
1. src/agent/model_resolver.rs:
   - Delete the import (41).
   - Delete trait methods `resolve_routed` (136-152) and `routing_policy` (154-164), and their impls (424-457, 459-484).
   - Delete tests:
     - the test-local `struct RoutingConfig` (~660-679), config_with_routing, cheap_ref, capable_ref
     - `routed_targets_resolve_when_configured`, `routed_targets_fall_back_when_unset_or_dangling`, `lane_targets_resolve_when_configured_and_fall_back_otherwise`, `an_empty_medium_tier_folds_down_to_routine`, `explicit_pins_beat_routing`, `routing_policy_follows_the_flag_and_carries_the_knobs`, `routing_config_never_changes_the_resolve_chain`
   - KEEP `workflow_policy_routing_table_unchanged`.
2. turn.rs: replace `model_routing::new_turn_id` (~485, 624, 1845) with `super::training::new_turn_id`.
3. Delete src/agent/model_routing.rs and `pub mod model_routing;` in agent/mod.rs.
   - In src/lib.rs, replace `pub use crate::agent::model_routing;` with `pub use crate::agent::training as model_routing;`.
   - Search for other `crate::agent::model_routing` users and point them at `crate::agent::training`.
4. src-tauri test at dispatch_routing.rs:~1528: change `mnemo::agent::model_routing::append_row` to `mnemo::model_routing::append_row`.
5. src/agent/route_question.rs:
   - Delete `use crate::memory::classifier::{Answer, Question};` (56), ROUTE_INSTRUCTIONS (78-81), DESCRIBE_* (83-97), `route_question` (148-174), `fold_target` (197-218) and `answer_confidence` (233-255).
   - Delete DEFAULT_MIN_CONFIDENCE_* (98-108) and `default_min_confidence` (220-231) unless the precondition kept them.
   - Rewrite LABEL_LADDER (112-118) as `[&str; 4]` of the four LABEL_* consts, and adjust `ladder_rank` (191-195) and `label_above` (257-267) to match.
   - Tests to delete: criteria_of, `question_has_four...`, `unoffered_*`, `two_extreme...`, `one_offered...`, `default_min_confidence_by_label_count`, `answer_confidence_reads...` (431-562, 611-652).
   - Tests to keep: all_offered, `label_above_skips_unoffered_labels`, `labels_and_tier_ids_map_both_ways`, the strikes, call_signature and steering tests.
   - Rewrite the module docs (5-52) to describe only labels, tiers and strikes. Drop the BTreeMap import if it is unused.
6. tests/eval/find_code_questions.json: replace the entry whose target is `route_question` with one targeting `tier_for_label` in src/agent/route_question.rs. Do NOT delete it; find_code.rs:1084 asserts at least 25 entries.

Rules:
- `label_above`, `tier_for_label` and `label_for_tier` return identical values for every input, as the kept tests prove.
- The model_resolver resolve chain is unchanged.

Traps:
- The workspace compiles as one unit, so the src-tauri test path must change in this sub-step.
- `OfferedLabels` must remain exported from the crate root.

Tests to add:
- `label_ladder_is_the_four_labels_in_order`: LABEL_LADDER equals [TRIVIAL, ROUTINE, INVOLVED, HARD].

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib route_question`
- `cargo test -p mnemo --lib model_resolver`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, plus route_knn.rs and the src-tauri routing code apart from the one test path.

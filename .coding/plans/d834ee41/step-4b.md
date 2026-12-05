**4b — Remove tool-choice steering (Laya picks memory/symbol/nudge for search)**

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

Intent: search and search_read always behave as with steering disabled.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

Files and edits:
1. Delete src/tool/agent/tool_choice.rs. In src/tool/agent/mod.rs, delete `pub mod tool_choice;` (69).
2. src/tool/agent/search.rs:
   - Delete the `tool_choice` field (519-522), `tool_choice: None` (548) and `with_tool_choice` (559-568).
   - Delete the steering block (1746-1778): steer_decision, steered, log_live, log_path and the match.
   - Then simplify the conditions:
     - `escape || !allow_memory` (1785) becomes `escape`
     - `escape || !allow_symbol` (1833) becomes `escape`
     - `prepended.is_some() || !allow_nudge` (1884) becomes `prepended.is_some()`
   - Delete `if log_live { log_decision(...) }` (1843-1852).
   - Tests to delete: `StubClassifier` (2199-2214), `steering_handle` (2216-2236), and every `tool_choice_*` test (3947-4025).
3. src/tool/agent/search_read.rs:
   - Delete the field (79-81), the init (109) and `with_tool_choice` (122-131).
   - Delete the steering block (~208-238) and its derived uses (~217, 230-234, 244, 277, 287-296, 329). Each `!allow_x` term disappears, the same way as in search.rs.
   - Tests to delete: `StubClassifier` (645-660), `steering_handle` (662-682), and the tool_choice tests (1208-1288).
4. factory.rs:
   - Delete the import (72), field (346-350), init (699-703), `with_tool_choice` (741-748) and `set_tool_choice_enabled` (750-759).
   - The wiring (1780-1787) becomes the plain tool.
   - Delete test `tool_choice_gate_flips_live_through_the_factory` (3745-3762).
5. brain.rs: delete `tool_choice_flag` (490-495) and `.with_tool_choice(...)` (1259-1267). rewire.rs: delete the `set_tool_choice_enabled` call (96-98).

Rules:
- Search output is byte-identical to the steering-off path: allow_memory, allow_symbol and allow_nudge were all true when steering was off.

Traps:
- Remove imports such as `Classifier`, `Arc`, `AtomicBool` or `training_log_dir` if they are now unused in search.rs or search_read.rs.
- `!allow_x` simplifications must keep the `escape` semantics.

Tests to add: none. The existing search tests prove the unchanged behaviour.

Tests to delete: as listed above.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib tool::agent`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list.

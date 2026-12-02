**4a — Remove memory auto-typing (Laya retypes memory_write titles)**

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

Intent: memory_write never consults a classifier. The title the writer gives is stored byte for byte.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

Files and edits:
1. Delete src/memory/auto_typing.rs. In src/memory/mod.rs, delete `pub mod auto_typing;` (line 12).
2. src/tool/memory/mod.rs:
   - imports: delete `use crate::memory::auto_typing::{self, TypingDecision};` (26).
   - Delete `use crate::memory::classifier::Classifier;` (28) if it is now unused.
   - `use std::sync::atomic::{AtomicBool, Ordering};` (19) becomes unused; line ~356 uses the fully qualified path. Delete it.
   - `use std::sync::{Arc, RwLock};` (20): drop `RwLock` if it is unused.
   - Delete the `typing` field (docs 90-93) and `typing: None` in `new()` and `with_knowledge()`.
   - Delete `with_auto_typing` (149-156) and `pub struct AutoTypingHandle` plus its impl (159-178).
   - In the write path, delete the whole typing block (244-282). `title` keeps the writer's value; change `let mut title` to `let title` if it is no longer mutated.
   - Delete the `typing_note` appends (410-413, 460-463) and the `"auto_typed": typing_note` JSON keys (421, 478).
   - Delete `auto_typing_note` (487-494) and `keep_writer_note` (496-515).
   - Tests to delete: `StubTypingClassifier` (~2101-2122), `typing_handle` (2124-2134), `auto_typing_disabled_leaves_the_title_byte_identical`, `auto_typing_confident_stub_retypes_a_mistyped_record`, `auto_typing_low_confidence_keeps_the_writers_prefix`, `auto_typing_types_an_unprefixed_title` (2136-2303).
3. src/agent/runtime/factory.rs:
   - Drop `AutoTypingHandle` from the use at 79-82.
   - Delete the `typing` field (341-345) and its init (686-690).
   - Delete `with_auto_typing` (721-728) and `set_auto_typing_enabled` (730-739).
   - In mk_write (~2029-2034), replace `match &typing { ... }` with the plain `tool`.
   - Delete test `auto_typing_gate_flips_live_through_the_factory` (3727-3743).
4. src/agent/runtime/brain.rs:
   - Delete `auto_typing_flag` (487-489) and `.with_auto_typing(...)` (1251-1258).
   - Keep the builder chain's final `;` valid.
   - src/agent/runtime/rewire.rs: delete the `set_auto_typing_enabled(...)` call (93-95).
5. src/agent/prompt.rs: in MEMORY_RECORDS (~298), delete the sentence "With Laya auto-typing enabled (opt-in), a confident classifier may correct the prefix (low confidence keeps yours) — still choose it well." and its blank line (308-309). No byte-pin test exists; grep for `auto-typing` in tests to confirm.

Rules:
- memory_write output for the same input is byte-identical to the old disabled-typing path, except that the `auto_typed` key is gone. It was absent or null when disabled; check its old value and drop it either way.
- LayaConfig.auto_type_memories still exists in config. Do not touch it; 5d removes it. If its only reader was brain.rs, it is a pub field and will not warn.

Traps:
- `crate::memory::classifier` must stay; other users remain until 5c.
- Check rewire.rs for a now-unused `laya` local, and delete it if one is left.

Tests to add:
- `memory_write_keeps_the_writers_title_verbatim`, in src/tool/memory/mod.rs tests. A mistyped prefix such as "HOW: x" with kind spec is stored unchanged, and the result JSON has no `auto_typed` key.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib tool::memory`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, plus memory/classifier.rs and config.

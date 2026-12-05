**4c — Move the kept training helpers into src/agent/training.rs**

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

Intent: the shared kNN training plumbing lives in one module that survives the later deletions. This sub-step makes no behaviour change.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

New file src/agent/training.rs:
- Start it with a module doc saying it holds the kNN training-log plumbing (`~/.mnemo/laya/training/`), kept after the Laya removal.
- Move these items, keeping their bodies verbatim:
  - `pub fn training_log_dir() -> PathBuf` (from failure_triage.rs:686-689; body `global_config_dir().join("laya").join("training")`)
  - `pub type EmbedderGetter = Arc<dyn Fn() -> Arc<dyn Embedder> + Send + Sync>;` (from failure_triage_knn.rs:77)
  - `pub fn new_turn_id(agent_id: &str) -> String` (model_routing.rs:383)
  - `pub fn append_row<T: Serialize>(path: &Path, row: &T)` (389-406; keep the exact signature as in the source)
  - `pub fn now_millis() -> u64` (409-415)

Edits:
1. src/agent/mod.rs: add `pub mod training;` next to the other pub mods (50-68) and a doc line.
2. failure_triage.rs: replace the fn with `pub use super::training::training_log_dir;`.
   - failure_triage_knn.rs: replace the type with `pub use super::training::EmbedderGetter;`.
   - model_routing.rs: replace the three fns with `pub use super::training::{append_row, new_turn_id, now_millis};`.
   - Drop the imports these modules no longer need.
3. route_knn.rs:76: `use super::failure_triage_knn::EmbedderGetter;` becomes `use super::training::EmbedderGetter;`.
4. src/lib.rs:
   - Change the re-exports (65-68) so `training_log_dir` and `EmbedderGetter` come from `crate::agent::training`. Add `pub use crate::agent::training::{training_log_dir, EmbedderGetter};`.
   - Keep `read_rows`, `training_log_path` and `FailureLogRow` from failure_triage.
   - Keep `pub use crate::agent::model_routing;`.

Rules:
- The paths are byte-identical: `~/.mnemo/laya/training/`.
- The JSONL format and append_row's best-effort/create-parent behaviour are unchanged.

Traps:
- A duplicate re-export of `training_log_dir` at the crate root would not compile. Re-export it exactly once.
- Move the model_routing.rs test `routing_log_path_sits_beside_the_failure_triage_log` (797-803) only if it still compiles; otherwise leave it until 4f.

Tests to add, in training.rs `#[cfg(test)] mod tests`:
- `training_log_dir_unchanged`: asserts `training_log_dir().ends_with(Path::new("laya").join("training"))` and that it starts with `crate::config::global_config_dir()`.
- `append_row_appends_one_json_line_and_creates_the_parent`: uses a tempfile dir and a nested non-existent parent. Two appends give two lines, each parsing as JSON.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib agent::training`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, and all callers of these helpers. They keep using the old paths through the re-exports.

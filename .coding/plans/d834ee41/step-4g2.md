**4g2 — Delete the failure-triage modules and their wiring**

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

Intent: no FailureTriageHandle or KnnClassifier exists.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

Files and edits:
1. Delete src/agent/failure_triage.rs and src/agent/failure_triage_knn.rs, and their `pub mod` lines (56, 57) in agent/mod.rs, including the docs.
2. loop_impl.rs: delete the import (16), the field failure_triage (617-623), its init (1238), `with_failure_triage` (1421-1432) and `failure_triage()` (1868-1873). If 4g1 already removed these, skip.
3. factory.rs: delete the import (76), field (351-356), init (691-694), `with_failure_triage` (765-778), `set_failure_triage_enabled` (803-811), `set_failure_triage_knn_enabled` (813-823) and the attach (1437-1444).
4. brain.rs: delete 533-569 (triage handle construction using training_log_path/KnnClassifier) and `.with_failure_triage(failure_triage_handle)` (1268-1273). rewire.rs: delete the triage setters (99-104).
5. src/lib.rs: drop `read_rows`, `training_log_path` and `FailureLogRow`. Keep `pub use crate::agent::training::{training_log_dir, EmbedderGetter};`.

Rules:
- Training files already on disk are left untouched (no migration, no deletion).

Traps:
- src-tauri must not use read_rows, training_log_path or FailureLogRow. This was verified at 14293f60; re-check with search.
- route_knn.rs must import EmbedderGetter from training (done in 4c).

Tests to add: none. Tests to delete: those inside the deleted files.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib agent::`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list.

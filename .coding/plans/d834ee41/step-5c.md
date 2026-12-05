**5c — Delete laya.rs and memory/classifier.rs, and clean up crate exports and dependencies**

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

Intent: no Laya runtime or classifier code is left in the kernel.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

Files and edits:
1. Delete src/host/laya.rs and `pub mod laya;` in host/mod.rs. In src/lib.rs, delete `pub use crate::host::laya;` (88) and its comment (85).
2. Delete src/memory/classifier.rs. In src/memory/mod.rs, delete `pub mod classifier;` (13) and `pub use classifier::{Answer, Classifier, ClassifierStatus, LayaClassifier, NoClassifier, Question};` (39).
3. Cargo.toml (112-117): remove zip, tar and flate2 with their comments, ONLY if a search shows no other kernel use (`zip::`, `tar::`, `flate2::`). src-tauri/Cargo.toml (41-49): update only comments mentioning Laya, and do not change deps unless they are now unused.
4. tests/integration/policy.rs (161-164): delete the `("src/host/laya.rs", "Job Objects, CREATE_NO_WINDOW, process-tree kill")` entry.
5. tests/eval/find_code_questions.json: replace the `await_shared_ready`/src/host/laya.rs entry with one targeting `RouteKnn` in src/agent/route_knn.rs. Keep at least 25 entries.
6. Fix stale doc references to laya.rs or the classifier in comments that the compiler links. Search for `laya::` and `classifier::` in doc links.
7. Remove the shared_service watchdog. 5a left it in place because laya.rs still used it, so it goes here together with laya.rs. In src/host/shared_service.rs:
   - Delete WATCHDOG_POLL and WATCHDOG_IDLE, the private `exe_name` wrapper, watchdog_binary, watchdog_args, spawn_detached, run_watchdog, run_watchdog_command and is_service_dir, plus the watchdog tests.
   - KEEP every must-keep shared_service item listed above, including kill_service_tree, kill_detached_tree and detach. Keep the test helpers only if kept tests use them.
   - Reword the module docs and any ServiceInfo or SPAWN_LOCK_WAIT docs that mention the watchdog. Drop imports that become unused.
   - In src-tauri/mnemo2-app/src/mnemo2_mcp.rs, delete the `"laya-watchdog"` arm and its comment. It must go in the same commit as run_watchdog_command.
8. Trim src/agent/route_question.rs, per the plan decision of 2026-12-03. Delete the leftovers that no longer have any caller in the workspace: `route_question`, `is_offered`, `fold_target`, `ROUTE_INSTRUCTIONS`, the `DESCRIBE_*` constants, `LABEL_LADDER` and its test, and `DEFAULT_MIN_CONFIDENCE_*`. Before each deletion, check with graph_context or git grep that no caller is left in src or src-tauri. Keep everything on the must-keep route_question list.

Rules: no behaviour change; this removes dead code only.

Traps:
- Any remaining `Classifier` reference fails the build; search the whole workspace.
- The policy.rs entry list may be asserted against real files, so deleting the file without the entry fails tests.
- Cargo.lock changes are expected when deps are removed.

Tests to add: none.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib host::`
- `cargo test --test policy`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, plus models_host.rs, embed_download.rs and host/util.rs.

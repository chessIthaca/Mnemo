**5a — Move the generic host helpers to src/host/util.rs and remove the shared_service watchdog**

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

Intent: the helpers that models_host and embed_download use no longer live in laya.rs. The laya-watchdog subprocess mode is gone.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

New file src/host/util.rs, with bodies moved verbatim from src/host/laya.rs:
- `pub fn exe_name(stem: &str) -> String` (186-193; keep the exact signature)
- `pub(crate) fn dir_size(path: &Path) -> u64` (250-265)
- `pub fn hide_console_window(cmd: &mut Command)` (268-280; keep the exact signature and cfg attrs)
- Move their tests `exe_name_and_venv_bin...` (~2508) and `dir_size_sums...` (2601-2608) along with them.
- Add `pub mod util;` in src/host/mod.rs (near `pub mod laya;` at 20).

Edits:
1. laya.rs: delete the three fns. laya.rs callers use `super::util::{exe_name, dir_size, hide_console_window}` (laya.rs is deleted in 5c).
2. models_host.rs:591 and :1228: import from `crate::host::util`. embed_download.rs:252: `dir_size` from `crate::host::util`.
3. src/host/shared_service.rs:
   - Delete WATCHDOG_POLL and WATCHDOG_IDLE (64-71), the private exe_name wrapper (507-511), watchdog_binary, watchdog_args, spawn_detached, run_watchdog, run_watchdog_command and is_service_dir (513-689).
   - Delete the watchdog tests (938-1065).
   - KEEP kill_service_tree and kill_detached_tree, plus the test helpers wait_dead, test_service, long_lived_child and StubChild if kept tests use them.
   - Fix the module docs (9, 22-27). Drop the File/Stdio imports if they are unused.
4. src-tauri/mnemo2-app/src/mnemo2_mcp.rs: delete the comment and the `"laya-watchdog"` arm (302-313).

Rules:
- `exe_name`, `hide_console_window` and `dir_size` behave identically; the moved tests prove it.
- All of the must-keep shared_service items stay.

Traps:
- The workspace compiles as one unit, so the mnemo2_mcp arm and run_watchdog_command must go together.
- Check with graph_context whether laya.rs itself calls spawn_detached or run_watchdog. If it does, delete those laya.rs call paths only if they are dead; otherwise leave them and remove the watchdog in 5c together with laya.rs.

Tests to add: none beyond the moved ones.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib host::`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, plus models_host logic and process_tree.rs.

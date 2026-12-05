**5b — Remove the Laya surface from headless Setup (classifier status, setup, hosted key, reattach)**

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

Intent: Setup has no Laya runtime, classifier slot or hosted-classifier API.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

Files and edits:
1. src/headless/setup.rs:
   - Delete the imports (114-115) that become unused.
   - Delete `SetupStep::LayaRuntime` (137-142) and its Display arm (157-159).
   - Delete `LiveHandles.classifier_slot` (310-313) and its init (~702).
   - Delete `SetupStatus.classifier` (390-396) and its status_from_config fill (2334-2453).
   - `ReloadOutcome::Reloaded { laya_changed }` (410-417) becomes the unit variant `Reloaded`. Fix the notice arms (445-452) and delete LAYA_RESTART_NOTICE (472-474). `notice()` and `reloaded()` must keep their signatures.
   - Delete the Setup fields laya (501-504) and classifier_status (505-508), and their inits (581-586, 598-599, 680-688).
   - Delete the patch_settings laya_enabled guard (731-751). Before you do, check with graph_context whether SettingsSaveDto.laya_enabled still exists. If it does, the patch simply no longer has a guard; 5d removes the field.
   - In reload_if_changed (1022-1030), the `live_laya` keep-block goes and the result is `Reloaded`.
   - Delete laya_manager (1044-1050), classifier_setup (1052-1193), attach_decision, attach_laya (1195-~1397), classifier_slot (1399), live_laya_enabled (1419) and classifier_status_to_event (1430-~1465).
   - Delete the hosted fns (2126-2273): set_laya_hosted_key, has_laya_hosted_key, laya_hosted_key, test_laya_hosted, attach_hosted, reattach_laya.
   - Tests to delete:
     - enable_laya_in_config, doctor_installed_laya, `attach_decision_requires...`
     - `laya_hand_edit_is_deferred_to_the_next_start`
     - all `attach_laya_*` tests
     - hosted_stub, set_hosted_laya_in_config, assert_no_managed_runtime
     - the hosted tests (3808-4039)
   - Delete `start_engine` (3783) only if graph_context shows no kept test uses it.
2. src/headless/error.rs: delete `unsupported_patch` (136-144) and `setup_in_flight` (146-155) if they are now unused (both pub(crate)).
3. src/agent/runtime/brain.rs: delete the fields classifier_status (85-88) and classifier_slot (89-96), their locals (468-486) and the struct inits (1381-1382). If Setup passes them in, remove those arguments too.
4. tests/integration/headless_setup.rs:
   - Drop `ClassifierStatus` from the import (22) and the asserts at ~115 and ~547.
   - Delete `classifier_setup_disable_persists_and_reports_done`, `classifier_setup_rejects_a_second_enable_with_setup_in_flight`, `laya_manager_roots_at_the_config_dir` and `patch_settings_rejects_the_classifier_flag_with_a_stable_code`.
   - tests/integration/headless.rs: delete `classifier_setup_flip_reaches_the_live_config_before_the_guard` (1350-1407).

Rules:
- `reload_if_changed` still reloads exactly when the config changed. Its notice text for a plain reload is unchanged.

Traps:
- Public API break: `SetupStatus.classifier` and `SetupStep::LayaRuntime` disappear. src-tauri no longer uses them after step 3; re-check with search over src-tauri.
- headless/mod.rs re-exports (65-70) stay; remove only names that no longer exist.
- memory/classifier.rs stays until 5c.

Tests to add:
- `reload_outcome_reloaded_carries_no_laya_notice`, in setup.rs tests. A config change yields `Reloaded`, `reloaded() == true`, and no notice mentions Laya.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib headless`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, plus config/ (5d) and laya.rs (5c).

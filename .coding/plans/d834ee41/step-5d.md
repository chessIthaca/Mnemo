**5d — Remove LayaConfig and RoutingConfig from config; old tables are ignored and dropped**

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

Intent: `[general.laya]` and `[general.routing]` are no longer modelled. An old file still loads and is rewritten without them on the next save. A stale `laya-hosted` key is pruned on the next endpoints save. The `laya-hosted` endpoint name stays reserved.

Common: see the rules at the top.
- Use Mnemo's search, graph_context and graph_impact before Grep.
- Line numbers are from commit 14293f60; locate code by anchor text.
- `#![deny(warnings)]` applies, so remove anything left unused.

Files and edits:
1. src/config/general.rs:
   - Delete the GeneralSection fields `laya` (94-102) and `routing` (103-111).
   - Delete LayaConfig (struct ~200/214-337), DEFAULT_HOSTED_MODEL, deserialize_hosted_model, the HOSTED_URL_* consts, trim_hosted_url, deserialize_hosted_url, laya_flag_off (395), `impl LayaConfig` (399-459) and RoutingConfig (461-526).
   - Delete default_routing_threshold and routing_threshold_is_default (595+) if only RoutingConfig used them.
   - KEEP LegacyGeneralConfig, LegacyGeneralSection, LegacyRoutingConfig and merge_legacy_lanes (529+).
   - Tests to delete: `laya_section_is_omitted_while_default_and_written_once_touched` (1704), `hosted_model_round_trips_and_defaults` (1741), `hosted_url_round_trips_and_blank_is_none` (1772), `routing_gates_round_trip_and_legacy_lanes_are_not_serialized` (1856), `routing_section_is_omitted_while_default_and_written_once_touched` (1890), `laya_failure_triage_flags_default_off_and_round_trip` (2151), `laya_steer_tool_choice_counts_as_touched` (2191), `laya_reflex_counts_as_touched` (2208).
   - Keep `laya_removed_mode_endpoint_and_checkpoint_keys_are_ignored` (2031); adapt it if it references LayaConfig.
   - Make sure GeneralSection does NOT use `deny_unknown_fields`, so old tables are ignored.
2. src/config/mod.rs:
   - Drop `LayaConfig` and `RoutingConfig` from the re-export (32-38).
   - In save_all (~385-393), the keep-predicate `name.starts_with("mcp-") || name == keys::LAYA_HOSTED_KEY` becomes `name.starts_with("mcp-")`, so a stale laya-hosted key is pruned on the next endpoints save. Update the comment.
   - Replace test `save_all_preserves_the_hosted_laya_key_on_disk` (1434) with `endpoints_save_prunes_laya_hosted_key`.
3. src/config/keys.rs: keep `LAYA_HOSTED_KEY` (39), because patch.rs still uses it. Reword its doc (36): "Formerly the hosted Laya classifier's key; the name stays reserved and a stale entry is pruned on save." Keep its test (502-506).
4. src/config/patch.rs: keep the reservation (204-210). You may shorten the message to "reserved"; keep the substring `'laya-hosted' is reserved`. Keep `validate_endpoint_set_rejects_the_reserved_laya_hosted_name` (713) and add `laya_hosted_endpoint_name_still_rejected` (see below).
5. src/config/settings_dto.rs:
   - Delete `RoutingConfigDto` (95-~110).
   - Delete the patch fields laya_enabled, laya_auto_type_memories, laya_steer_tool_choice, laya_failure_triage, laya_failure_triage_knn, laya_routing, laya_reflex and laya_hosted_url (268-304), and `routing` (379-382).
   - Delete the validation (592-~605) and the apply blocks (650-672, 806-815).
   - Tests to delete: `laya_patch_applies_enabled` (935), `laya_patch_applies_auto_typing` (951), `laya_patch_applies_steer_tool_choice` (969), `laya_patch_applies_failure_triage_flags` (987), `routing_patch_set_clear_keep_and_threshold_validation` (1329), `laya_reflex_patch_round_trips_and_keeps` (1394), `routing_patch_distinguishes_absent_from_null` (1526).
   - Delete the routing rows in the table-driven tests at ~1555 and ~1677.
   - If the DTO derives `deny_unknown_fields`, remove that only for these keys by checking; otherwise a frontend that still sends `laya_*` would break. Report what you find.
   - Update the comment at ~757 that mentions [general.routing].
6. Fix any remaining consumers: search the workspace for `.laya.`, `general.routing`, `LayaConfig` and `RoutingConfig`. model_resolver tests were already cleaned in 4f.

Rules:
- Loading a config with `[general.laya]` and `[general.routing]` tables succeeds. Every other setting loads identically.
- Saving writes neither table.
- `[general.verify]` and the legacy lane merge are unchanged.

Traps:
- Config compatibility tests must keep passing, including the merge_legacy_lanes tests and `laya_removed_mode_endpoint_and_checkpoint_keys_are_ignored`.
- `laya_flag_off` is used only by LayaConfig and RoutingConfig, so delete it with them.
- The workspace compiles as one unit, so check src-tauri for `RoutingConfigDto` or the `laya_*` DTO fields. Step 3 should have removed them; if any remain, STOP and report.

Tests to add:
- `old_laya_and_routing_tables_are_ignored_and_dropped_on_save`, in general.rs tests. Parse a TOML string with `[general.laya] enabled = true, routing = true, hosted_url = "https://x"` and `[general.routing] threshold = 0.9`, plus one normal setting. It loads OK and the normal setting is kept. Re-serializing contains neither "laya" nor "[general.routing]".
- `endpoints_save_prunes_laya_hosted_key`, in config/mod.rs tests, using a temp config dir. On disk, keys.toml holds `laya-hosted = "k1"` plus an `mcp-x` key. After save_all, `laya-hosted` is gone and `mcp-x` is kept.
- `laya_hosted_endpoint_name_still_rejected`, in patch.rs tests. validate_endpoint_set with an endpoint named "laya-hosted" errors with `'laya-hosted' is reserved`. The existing test may be renamed to this name instead of adding a duplicate.

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test -p mnemo --lib config`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `cargo test --test boundary`

Don't touch: the global list, plus endpoints.rs (comments at 48/139 may be reworded only), config_watcher.rs, memory_watcher.rs, memory/integrity.rs and process_tree.rs. Their remaining "laya" mentions are paths, branch names or comments, and are kept on purpose.

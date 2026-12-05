**Sub-step 3.2 — delete the automatic Laya check and the `laya` indexing pass**

Tool rule (applies to this whole sub-step): use Mnemo's own tools before Grep/Glob/shell grep. Use search / search_read to find code; before deleting or renaming any symbol run graph_impact on it (and graph_context for callers) and fix every caller in this sub-step; use memory_search for earlier decisions. Fall back to grep only for the exact-string checks in the Done checklist, TOML/JSON keys and string literals.

Context: Plan d834ee41 step 3 removes Laya from src-tauri. Steps 1 and 2 have merged, and sub-step 3.1 has merged: `routing_settings.rs` exists and `laya_settings.rs` is gone. Line numbers are approximate: find code by symbol.

Intent: the automatic Laya routing check (`src-tauri/src/mnemo2/laya_check.rs`) goes away with everything that starts it and the status-line pass it reported on.

Files (exactly these):
1. DELETE `src-tauri/src/mnemo2/laya_check.rs`
2. `src-tauri/src/mnemo2/mod.rs`
3. `src-tauri/src/mnemo2/runtime.rs` (only `start_laya_check`)
4. `src-tauri/src/mnemo2/ipc.rs` (only the check start at project open)
5. `src-tauri/src/mnemo2/indexing.rs`

Edits:
1. Delete `laya_check.rs` (`spawn_laya_check`, `LayaCheck`, `laya_check_start` command, `checkpoint_stamp`, and its tests).
2. `mod.rs`:
   - delete `pub mod laya_check;` and its doc line ("The automatic Laya check (plan 8106337a)…");
   - delete `laya_check::laya_check_start,` from `generate_handler!`.
3. `runtime.rs`: delete the whole `pub async fn start_laya_check(&self, force: bool) -> Result<(), String>` method and its doc comment ("Run the automatic Laya check (plan 8106337a)…"). Leave `laya_manager`, `set_laya_manager`, `attach_laya` and the `laya` field alone: sub-step 3.4 removes them.
4. `ipc.rs`: in the project-open function, delete the 4-line comment "The Laya check (plan 8106337a) starts with the project…" and the block
   ```rust
   if let Err(error) = runtime.start_laya_check(false).await {
       eprintln!("mnemo2: the Laya check could not start: {error}");
   }
   ```
   Keep everything else, in particular the Laya *learnings* code (`laya_learnings_*`, `LAYA_LEARNINGS_CHANNEL`, `spawn_learnings_check…`): that is kept product data.
5. `indexing.rs`:
   - module doc: delete the paragraph "The automatic Laya routing check rides the same status as a third pass (`laya`)… It never touches `first_run` or the code pass.";
   - `IndexingSnapshot`: delete the field `pub laya: Option<IndexPass>,` and its doc line;
   - `enum PassKind`: delete the variant `Laya,`;
   - `IndexingTracker::apply`: delete the match arm `PassKind::Laya => &mut snapshot.laya,`;
   - delete the methods `pub fn begin_laya(&self) -> bool` and `pub fn clear_laya(&self)` with their docs;
   - tests: delete `begin_laya_is_single_flight`, `laya_pass_folds_progress_and_done`, `a_running_laya_pass_does_not_touch_the_code_pass_or_first_run`.

Rules and edge cases:
- The frontend reads `snapshot?.laya?.state` optionally (and step 2 removed the "laya" pass from the UI), so dropping the JSON key is safe. Do not edit `mnemo2/src`.
- `route_eval.rs` still contains the Laya eval functions after this sub-step (`run_check`, `needs_check`, `eval_fingerprint`, `apply_suggested_gates`, `check_summary`, `EvalRecord`, …). They are `pub`, so they cause no dead-code warning. Leave them: sub-step 3.3 removes them.

Traps:
- `#![deny(warnings)]`: after deleting `begin_laya`, check that no import in `indexing.rs` became unused. If one did, the compiler names it; remove it.
- `PassState::Running` is still used by other code: do not remove `PassState`.
- The `mnemo2` feature gate: use `--features mnemo2` with `-p mnemo-app`.
- `every_frontend_invoke_string_is_a_registered_command`: if it fails naming `laya_check_start`, step 2 has not merged. STOP and report.
- The other tests in `indexing.rs` build `IndexingSnapshot { memory: ..., ..IndexingSnapshot::default() }`, so they need no change.

Tests:
- `indexing::tests::*` (remaining: `folds_a_pass_from_start_to_done`, `a_lone_done_stays_invisible_and_a_failure_shows`, `a_first_run_blocks_until_its_pass_ends`, `unchanged_snapshots_are_not_rebroadcast`, `the_health_pass_*`, `embeddings_pass_folds_reembed_events`, `the_snapshot_serialises_the_embeddings_pass_under_its_key`) all pass unchanged.
- NEW in `indexing.rs`: `the_snapshot_has_no_laya_pass`. `IndexingTracker::new()`, apply one `PassKind::Code` started event, `serde_json::to_value(tracker.snapshot())`, assert the object has no `"laya"` key and still has `"code"`.
- `every_frontend_invoke_string_is_a_registered_command` passes.

Done checklist:
- [ ] `cargo build --workspace`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib indexing`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib every_frontend_invoke_string_is_a_registered_command`
- [ ] `cargo test --workspace --no-fail-fast`
- [ ] `cargo clippy --workspace --all-targets` (zero warnings)
- [ ] `cargo test --test boundary`
- [ ] `git grep -n -E "laya_check|start_laya_check|begin_laya|clear_laya|PassKind::Laya" -- src-tauri` returns nothing

Don't touch: `src/` (kernel), `mnemo2/src`, `route_eval.rs`, `routing_settings.rs`, `team*`, `dispatch_routing.rs`, `laya_learnings.rs`, the rest of `runtime.rs` (manager/attach/classifier code is sub-step 3.4).

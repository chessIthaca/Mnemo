**Sub-step 3.4 — runtime: remove the Laya manager hold and attach; remove `TeamRuntimeOptions.classifier`**

Tool rule (applies to this whole sub-step): use Mnemo's own tools before Grep/Glob/shell grep. Use search / search_read to find code; before deleting or renaming any symbol run graph_impact on it (and graph_context for callers) and fix every caller in this sub-step; use memory_search for earlier decisions. Fall back to grep only for the exact-string checks in the Done checklist, TOML/JSON keys and string literals.

Context: Plan d834ee41 step 3. Steps 1 and 2 have merged, and sub-steps 3.1–3.3 have merged. Step 1 removed `TeamRuntime.classifier`, `set_classifier_for_test` and `classifier_slot_for_test`, but deliberately KEPT the pub field `TeamRuntimeOptions.classifier`. This sub-step removes it. Find code by symbol; line numbers are approximate.

Intent: the lead no longer attaches a Laya classifier at engine start, holds no `LayaManager`, and the team options carry no classifier slot.

Files:
1. `src-tauri/src/mnemo2/runtime.rs`
2. `src-tauri/src/mnemo2/runtime/tests.rs`
3. `src-tauri/src/mnemo2/team.rs`
4. Mechanical one-line deletions of `classifier: None,` inside `TeamRuntimeOptions { ... }` literals in: `src-tauri/src/mnemo2/backlog.rs` (1), `src-tauri/src/mnemo2/runtime/trace_tests.rs` (1), `src-tauri/src/mnemo2/team/mutation_sweep.rs` (1), `src-tauri/src/mnemo2/team/placement.rs` (1), `src-tauri/src/mnemo2/team/remote.rs` (1), `src-tauri/src/mnemo2/team/remote_testkit.rs` (1), `src-tauri/src/mnemo2/team/tests.rs` (all remaining), `src-tauri/mnemo2-app/tests/remote_agent_e2e.rs` (1), `src-tauri/mnemo2-app/tests/remote_team_e2e.rs` (1). Find them with `git grep -n "classifier:" -- src-tauri`. Delete only lines inside `TeamRuntimeOptions { ... }` literals.

### 1. `runtime.rs`
- Delete `use mnemo::laya::LayaManager;`.
- `struct LeadRuntime`: delete the field `laya: std::sync::Mutex<Option<Arc<LayaManager>>>,` and its 7-line doc ("The managed Laya runtime the engine attached at start…").
- In the constructor literal: delete `laya: std::sync::Mutex::new(None),`.
- In the open path (where `TeamRuntime::open(TeamRuntimeOptions { ... })` is called): delete `let classifier = setup.classifier_slot();` and the field line `classifier,`. KEEP the preceding `let setup = mnemo::headless::Setup::open(...)...for_engine(&engine);`: it is still used by `runtime.start_config_watcher(&setup)`.
- `knowledge_tools` doc: replace the sentences "Left out: the Laya auto-typing gate (… enabled and installed) and the engine's agent-root note" with "Left out: the engine's agent-root note".
- `shutdown`: delete the comment "Stop the managed Laya sidecar BEFORE the engine drops…" and the `if let Some(laya) = self.laya.lock()...take() { laya.stop(); }` block.
- `start_engine`: delete the comment "The classifier attach is last and never gates the start…" and `self.attach_laya(&engine).await;`.
- Delete the methods `async fn attach_laya(&self, engine: &Arc<Engine>)` (with its doc and the TODO block), `pub fn laya_manager(&self) -> Option<Arc<LayaManager>>` and `pub fn set_laya_manager(&self, manager: Arc<LayaManager>)`, each with its doc.

### 2. `team.rs`
- Delete `use mnemo::memory::classifier::ClassifierSlot;`.
- `TeamRuntimeOptions`: delete `/// The engine's live Laya classifier slot, shared with every session.` and `pub classifier: Option<ClassifierSlot>,`.
- In `TeamRuntime::open`, delete any remaining read of `options.classifier` (e.g. `let _ = options.classifier;` or a destructure binding). Run `git grep -n "classifier" -- src-tauri/src/mnemo2/team.rs` afterwards. Only prose comments may remain; reword any that say "Laya decides" to "the kNN hint".

### 3. `runtime/tests.rs`
- Delete `classifier: None,` in every `TeamRuntimeOptions { ... }` literal (about 22).
- Delete the helper `fn doctor_installed_laya(dir: &Path)` (it uses `mnemo::laya::...`). KEEP `fn enable_laya_in_config(dir: &Path)`: the new test uses it.
- Delete these tests if present (step 1 may already have removed some): `laya_disabled_leaves_the_classifier_slot_empty`, `laya_enabled_and_installed_fills_the_slot_and_shutdown_stops_it`, `production_lead_open_wires_the_live_classifier_slot`.
- Also delete these if step 1 left them: `struct DispatchRoutingClassifier` with its `impl mnemo::memory::Classifier`, and any test still calling `setup.classifier_slot()`, `runtime.laya_manager()` or `mnemo::memory::classifier::ClassifierStatus`.
- NEW test (copy the open pattern of the deleted `production_lead_open_wires_the_live_classifier_slot`):
  ```rust
  /// A config.toml that still carries the retired `[general.laya]` table
  /// opens a lead and its team normally: nothing attaches, nothing is
  /// installed under the config dir.
  #[tokio::test]
  async fn lead_opens_with_a_leftover_laya_table() {
      crate::mnemo2::test_budget::within_budget("lead_opens_with_a_leftover_laya_table", async move {
          let git = TestGit::fake();
          let root = tempfile::tempdir().expect("workspace");
          let config = tempfile::tempdir().expect("config");
          let state = tempfile::tempdir().expect("state");
          write_config(config.path(), &["scripted-a"]);
          enable_laya_in_config(config.path());
          let runtime = LeadRuntime::open_inner(
              options(&git, &root, &config, &state),
              Some(Arc::new(ScriptedLlm::new(Vec::new()))),
          )
          .await
          .expect("the lead opens with a leftover [general.laya] table");
          runtime.team_handle().await.expect("the team opens");
          assert!(
              !config.path().join("laya").exists(),
              "opening a lead installs nothing under <config>/laya"
          );
          runtime.shutdown().await;
      })
      .await;
  }
  ```
  If `enable_laya_in_config` ends up with no caller, delete it too.

Rules and edge cases:
- Behaviour must equal today's "Laya disabled" start: the engine's classifier slot simply stays empty. Do not add any replacement.
- Do NOT touch kernel code (`src/`): `Setup::attach_laya`, `Setup::classifier_slot` and `LayaManager` still exist there and are removed in later steps. src-tauri just stops calling them.

Traps:
- `#![deny(warnings)]`: after deleting `attach_laya`, imports such as `Engine` may become unused in `runtime.rs` only if nothing else uses them. Let the compiler decide; never add `#[allow]`.
- Every `TeamRuntimeOptions { .. }` literal without the field compiles only once the field is gone. Do all deletions in the same change. `mnemo2-app/tests/remote_*_e2e.rs` compile only with `--features slow-e2e`: plain `cargo build`/`cargo test --workspace` skip them, so they would silently stay broken. Run the slow-e2e `--no-run` command below.
- `--features mnemo2` is needed for `-p mnemo-app` runs.
- Team/runtime tests wrap their bodies in `crate::mnemo2::test_budget::within_budget` / `within_budget_sync`.
- Tests use tempdirs; never the real `~/.mnemo`.

Tests:
- `runtime::tests::lead_opens_with_a_leftover_laya_table` (new): an old `[general.laya]` table is harmless and nothing gets installed.
- All other `runtime::tests`, `trace_tests`, `team::tests`, `backlog` tests and the remote team tests pass unchanged apart from the deleted field line.

Done checklist:
- [ ] `cargo build --workspace`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib lead_opens_with_a_leftover_laya_table`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib runtime::`
- [ ] `cargo test -p mnemo2-app --features slow-e2e --no-run`
- [ ] `cargo test --workspace --no-fail-fast`
- [ ] `cargo clippy --workspace --all-targets` (zero warnings)
- [ ] `cargo test --test boundary`
- [ ] `git grep -n -E "ClassifierSlot|classifier_slot|LayaManager|laya_manager|attach_laya|mnemo::laya" -- src-tauri ':!src-tauri/mnemo2-app/src/mnemo2_mcp/hooks_tests.rs'` returns nothing (hooks_tests.rs holds "LayaManager" only as a grep-text fixture string)

Don't touch: `src/` (kernel), `mnemo2/src`, `dispatch_routing.rs`, `routing_settings.rs`, `route_eval.rs`, `mnemo2-app/src/mnemo2_mcp.rs` (its `laya-watchdog` arm is step 5), `hooks_tests.rs`, `laya_learnings.rs`.

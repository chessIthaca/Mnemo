**Sub-step 3.5 — drop the classifier gates from `RoutingSettings`, add the one-time Laya disk cleanup, final sweep**

Tool rule (applies to this whole sub-step): use Mnemo's own tools before Grep/Glob/shell grep. Use search / search_read to find code; before deleting or renaming any symbol run graph_impact on it (and graph_context for callers) and fix every caller in this sub-step; use memory_search for earlier decisions. Fall back to grep only for the exact-string checks in the Done checklist, TOML/JSON keys and string literals.

Context: Plan d834ee41 step 3, context decisions 3 and 7. Steps 1 and 2 have merged, and sub-steps 3.1–3.4 have merged. `RoutingMode` keeps ALL variants (`off|shadow|suggest|auto`): an unknown variant would make the whole `[routing]` table fall back to defaults. Find code by symbol name.

Intent:
- (a) `RoutingSettings` loses the classifier-only gates `min_confidence_4/3/2`, along with `threshold_for` and `routing_question`.
- (b) On app start, a best-effort background cleanup deletes the retired Laya runtime files under `~/.mnemo/laya/` and `~/.mnemo/run/laya/`. It never deletes the kNN log `training/dispatch_routing.jsonl` or `training/learnings_imports.json`.
- (c) Comments and the final grep.

Files:
1. `src-tauri/src/mnemo2/dispatch_routing.rs`
2. NEW `src-tauri/src/mnemo2/laya_cleanup.rs`
3. `src-tauri/src/mnemo2/mod.rs`
4. `src-tauri/src/mnemo2/window_settings.rs` (comments only)
5. CONDITIONAL, only if a grep hits (see below): `src-tauri/src/mnemo2/team/dispatch.rs`, `src-tauri/src/mnemo2/team/review.rs`, `mnemo2/src/lib/routingSettings.ts` and its consumers/tests.

### 1. `dispatch_routing.rs`
- `RoutingSettings`: delete the fields `min_confidence_4`, `min_confidence_3`, `min_confidence_2` (and docs), and their three lines in `impl Default` (`route_question::DEFAULT_MIN_CONFIDENCE_*`). Update the struct doc: "the mode, the kNN hint gates (`knn_min_share`, `knn_min_rows`), the `auto` fallback tier, the nudge switch, …". `fallback_tier` doc: "The tier `tier: "auto"` runs on when the kNN hint does not clear." Keep `#[serde(default)]`, and do NOT add `deny_unknown_fields`: old files carrying `min_confidence_*` must still load.
- Delete `pub fn threshold_for(...)` with its doc.
- Delete `pub fn routing_question(...)` with its doc. If `classify_dispatch` (step 1's kNN-only version) still calls `routing_question(...)?` to bail out on fewer than two offered labels, replace that call with an explicit count check on the same offered set, e.g. `if offered.count() < 2 { return None; }` (use whatever the parameter is called; `EnabledTiers::offered()` returns `OfferedLabels`, which has `count()`).
- Delete the import `use mnemo::memory::classifier::{...};` (whatever is left of `Answer, Classifier, Question`). Keep `use mnemo::route_question;` if anything still uses it (`label_tier`, `EnabledTiers::offered`); the compiler decides.
- KEEP `EnabledTiers`: team code (`team/routing.rs` `next_tier_above`, the nudges, `dispatch_route_row`) uses it. KEEP `label_tier`, `RoutingMode` (all 4 variants) and all `DispatchRoutingRow` variants and fields.
- Module doc: delete the "**Question and gate** ([`routing_question`], [`threshold_for`])…" bullet; reword the rest to "kNN routing hint" wording without "Laya".
- If `git grep -n "threshold_for" -- src-tauri` still finds callers in `team/dispatch.rs` (`dispatch_route_row`, the `threshold:` field) or `team/review.rs` (the `threshold:` field of its route row), replace the whole `threshold: ...` expression with `threshold: settings.knn_min_share,` (`&settings` in review.rs reads the same field). If a function parameter (for example `enabled: EnabledTiers` in `dispatch_route_row`) becomes unused, remove the parameter and the argument at every call site the compiler lists. Never prefix it with `_`.
- Tests:
  - delete `gates_follow_the_label_count` and `routing_question_uses_the_kernel_question`;
  - in any remaining test (e.g. `one_enabled_tier_asks_nothing`), delete only the lines that call `routing_question`/`threshold_for`;
  - in `routing_settings_round_trip_and_keep_other_tables`, replace `min_confidence_4: 0.42, min_confidence_3: 0.51,` with `knn_min_share: 0.9,`;
  - NEW test:
    ```rust
    #[test]
    fn old_min_confidence_keys_load_and_drop_on_save() {
        let config = tempfile::tempdir().expect("config dir");
        let path = routing_settings_path(config.path());
        std::fs::write(
            &path,
            "[routing]\nmode = \"shadow\"\nmin_confidence_4 = 0.42\nmin_confidence_3 = 0.5\nmin_confidence_2 = 0.6\nknn_min_share = 0.85\n",
        )
        .expect("old settings");
        let settings = load_routing_settings(config.path());
        assert_eq!(settings.mode, RoutingMode::Shadow, "the old keys do not reset the table");
        assert!((settings.knn_min_share - 0.85).abs() < 1e-9);
        save_routing_settings(config.path(), &settings).expect("save");
        let saved = std::fs::read_to_string(&path).expect("read back");
        assert!(!saved.contains("min_confidence"), "{saved}");
        assert_eq!(load_routing_settings(config.path()), settings);
    }
    ```

### 2. NEW `laya_cleanup.rs` (exact code; add the copyright header)
```rust
//! The one-time removal of the retired Laya classifier's files (plan
//! d834ee41, context decision 7). Best-effort: a path that is missing or
//! cannot be removed (a file a still-running old `laya-serve` holds open)
//! is skipped and retried on the next start. Only the listed Laya-only
//! paths are ever touched; the kNN routing log and the learnings import
//! record under `laya/training/` are kept.

use std::path::{Path, PathBuf};

/// Directories directly under `<global>/laya/` only the Laya runtime used:
/// the uv binary (`bin/`), the venv, the HuggingFace cache and the markers.
const LAYA_DIRS: [&str; 4] = ["bin", "venv", "hf", "markers"];

/// Laya-only corpora and records under `<global>/laya/training/`.
const LAYA_TRAINING_FILES: [&str; 6] = [
    "failure_triage.jsonl",
    "routing.jsonl",
    "session_routing.jsonl",
    "reflex.jsonl",
    "tool_choice.jsonl",
    "route_eval.json",
];

/// Files under `<global>/laya/training/` that are NEVER deleted: the kNN
/// routing log and the learnings import record.
pub const KEPT_TRAINING_FILES: [&str; 2] = ["dispatch_routing.jsonl", "learnings_imports.json"];

/// Whether a loose entry directly under `<global>/laya/` is a Laya leftover:
/// a fine-tune output (`finetune-*`), a server log (`server-*.log`) or an
/// interrupted uv download (`uv-download-*`).
fn is_loose_laya_entry(name: &str) -> bool {
    name.starts_with("finetune-")
        || (name.starts_with("server-") && name.ends_with(".log"))
        || name.starts_with("uv-download-")
}

/// Remove the retired Laya files under `global_dir` (the `~/.mnemo` home);
/// returns how many top-level paths were removed. Never fails.
pub fn cleanup_laya_artifacts(global_dir: &Path) -> usize {
    let laya = global_dir.join("laya");
    let mut removed = 0;
    for name in LAYA_DIRS {
        removed += remove_entry(&laya.join(name));
    }
    if let Ok(entries) = std::fs::read_dir(&laya) {
        let mut loose: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_loose_laya_entry)
            })
            .collect();
        loose.sort();
        for path in loose {
            removed += remove_entry(&path);
        }
    }
    let training = laya.join("training");
    for name in LAYA_TRAINING_FILES {
        if KEPT_TRAINING_FILES.contains(&name) {
            continue;
        }
        removed += remove_entry(&training.join(name));
    }
    removed += remove_entry(&global_dir.join("run").join("laya"));
    removed
}

/// Remove one file or directory tree; `1` when it was removed, `0` when it
/// is missing or could not be removed.
fn remove_entry(path: &Path) -> usize {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    let result = if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    usize::from(result.is_ok())
}
```
Tests in the same file (`#[cfg(test)] mod tests { use super::*; ... }`), tempdirs only:
- `cleanup_removes_laya_artifacts_keeps_dispatch_log`. In `root = tempfile::tempdir()`, create (with `create_dir_all` and `std::fs::write`):
  - `laya/bin/uv.exe`, `laya/venv/Scripts/laya-serve.exe`, `laya/hf/model.bin`;
  - `laya/markers/english`, `laya/markers/finetune-english`;
  - a directory `laya/finetune-english/` holding `out.bin`;
  - `laya/server-123.log`, `laya/uv-download-uv.zip`;
  - `laya/keep.txt` (an unknown file);
  - `laya/training/dispatch_routing.jsonl` with content `"{\"event\":\"route\"}\n"` and `laya/training/learnings_imports.json` with content `"{}"`;
  - one file for each of the 6 `LAYA_TRAINING_FILES`;
  - `run/laya/watchdog.log` and `run/models/lease.json`.

  Assert:
  - `cleanup_laya_artifacts(root.path()) == 14`: 4 dirs + `finetune-english` + `server-123.log` + `uv-download-uv.zip` + 6 training files + `run/laya`;
  - each of those paths no longer exists;
  - `dispatch_routing.jsonl` and `learnings_imports.json` still exist with the exact same content;
  - `laya/keep.txt` and `run/models/lease.json` still exist;
  - a second call returns `0`.
- `cleanup_tolerates_missing_dir`: `cleanup_laya_artifacts(&root.path().join("absent")) == 0`, and on an existing empty root `== 0`. No panic.
- `kept_files_are_never_in_the_delete_list`: for each `kept` in `KEPT_TRAINING_FILES`, assert `!LAYA_TRAINING_FILES.contains(kept)` and `!is_loose_laya_entry(kept)`.

### 3. `mod.rs`
- Declare the module next to the other `pub(crate) mod` lines:
  ```rust
  /// The one-time removal of the retired Laya classifier's files at start.
  pub(crate) mod laya_cleanup;
  ```
- In `run()`'s `.setup(|app| { ... })` closure, right AFTER the existing `std::thread::spawn(move || match std::env::current_exe() { ... claude_code::install_bundled ... });` block (it already uses `config_dir`), add:
  ```rust
  // Remove the retired Laya classifier's files once, off the main thread
  // (plan d834ee41). The managed runtime lived under the machine-global
  // home, the run leases under the resolved config dir; clean both when
  // MNEMO_HOME makes them differ.
  let mut cleanup_roots = vec![config_dir.clone()];
  if let Some(home) = mnemo::training_log_dir().parent().and_then(|laya| laya.parent()) {
      if home != config_dir.as_path() {
          cleanup_roots.push(home.to_path_buf());
      }
  }
  std::thread::spawn(move || {
      let removed: usize = cleanup_roots
          .iter()
          .map(|root| laya_cleanup::cleanup_laya_artifacts(root))
          .sum();
      if removed > 0 {
          eprintln!("mnemo2: removed {removed} leftover classifier files");
      }
  });
  ```
  `mnemo::training_log_dir` is a crate-root re-export (`~/.mnemo/laya/training`) and is allowed by tests/boundary.rs.
- Update the doc above `pub mod dispatch_routing;`: "The dispatch-time routing hint (kNN over past outcomes) and the dispatch routing log's rows."

### 4. `window_settings.rs`
Comments only: module doc "the file the Laya page's `[routing]` table already occupies" becomes "the file the Tiers page's `[routing]` table already occupies". The test doc "leaves the `[routing]` table the Laya page wrote" becomes "leaves the `[routing]` table the Tiers page wrote".

### 5. CONDITIONAL frontend wire alignment (the plan's "don't touch mnemo2/src" only bends here)
Step 3 changed the Rust wire:
- `TiersTopControlWire` has no `laya_status`/`checkpoint`;
- `RoutingSettingsWire` has no `eval`;
- `RoutingLogSummary`: `laya_accuracy` became `hint_accuracy`, and `eval_date` is gone;
- `RoutingSettings` has no `min_confidence_*`.

Run:
`git grep -n -E "laya_status|checkpoint|laya_accuracy|eval_date|min_confidence|EvalRecord|\.eval\b|eval:" -- mnemo2/src ':!*.test.ts'`
- No hits: do nothing in `mnemo2/src`.
- Hits in `lib/routingSettings.ts` or its consumers (e.g. `components/TiersPage.svelte`):
  - remove those fields from the TS types, renaming `laya_accuracy` to `hint_accuracy`;
  - delete or rename their display. For example, `TiersPage.svelte` showing `min_confidence_4.toFixed(2)` would CRASH on an undefined value, so delete that row. A label "Laya accuracy" becomes "Hint accuracy".
  - update the matching `*.test.ts` fixtures;
  - run `npm test` and `npm run check` in `mnemo2/`.

  Unrelated "checkpoint" hits (e.g. `compaction_checkpoint`) are not part of this.

Traps:
- `#![deny(warnings)]`: after deleting `routing_question`/`threshold_for`, the imports `Question`/`Answer`/`Classifier` and possibly `route_question` become unused. Remove them. Never use `#[allow]`.
- Do not remove or rename any `RoutingMode` variant or `DispatchRoutingRow` field.
- `cleanup_laya_artifacts` must only ever run on tempdirs in tests. Nothing in `cfg(test)` may call it with `config_dir`, `training_log_dir()` or `resolve_config_dir`. The startup call lives only in the Tauri `.setup` closure, which tests never run.
- `--features mnemo2` is needed for `-p mnemo-app`. `cargo test -p mnemo-app --lib X` without it runs 0 tests.
- `every_frontend_invoke_string_is_a_registered_command` must still pass.
- Do not run `cargo fmt --all`.

Tests:
- `dispatch_routing::tests::old_min_confidence_keys_load_and_drop_on_save`: old gate keys neither reset the table nor survive a save.
- `dispatch_routing::tests::routing_settings_round_trip_and_keep_other_tables` (edited) and `settings_without_knn_keys_load_the_defaults` still pass.
- `laya_cleanup::tests::cleanup_removes_laya_artifacts_keeps_dispatch_log`: exact deletion list; the two kept files survive byte-identical; unknown files survive; idempotent.
- `laya_cleanup::tests::cleanup_tolerates_missing_dir`: a missing or empty home returns 0 without panicking.
- `laya_cleanup::tests::kept_files_are_never_in_the_delete_list`: guard for decision 7.

Done checklist:
- [ ] `cargo build --workspace`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib laya_cleanup`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib dispatch_routing`
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib every_frontend_invoke_string_is_a_registered_command`
- [ ] `cargo test -p mnemo2-app --example mnemo2_route_eval`
- [ ] `cargo test -p mnemo2-app --features slow-e2e --no-run`
- [ ] `cargo test --workspace --no-fail-fast`
- [ ] `cargo clippy --workspace --all-targets` (zero warnings)
- [ ] `cargo test --test boundary`
- [ ] if you touched `mnemo2/src`: `npm test` and `npm run check` in `mnemo2/`
- [ ] Final step-3 grep, which must print nothing:
  `git grep -n -w -E "Classifier|ClassifierStatus|ClassifierSlot|LayaClassifier|LayaConfig|LayaManager|classifier_setup|classifier_slot|attach_laya|threshold_for|routing_question|min_confidence_4|min_confidence_3|min_confidence_2" -- src-tauri ':!src-tauri/mnemo2-app/src/mnemo2_mcp/hooks_tests.rs'`
  and `git grep -n -E "mnemo::laya|route_question::route_question|laya_status|laya_setup|laya_disable|save_laya_settings|save_laya_hosted|laya_test_hosted|laya_check|laya-event|LAYA_EVENT_CHANNEL|hosted_url|LAYA_HOSTED_KEY" -- src-tauri`.
- [ ] `git grep -il laya -- src-tauri`: every remaining hit must be one of these, listed in the commit message:
  - kept kNN data paths and `laya_learnings` (`laya_learnings.rs`, `ipc.rs` learnings code, `quality.rs`, `phase3.rs` `.coding/laya/`, `route_labels.rs`, `tauri.conf.json` resource);
  - serde aliases / old-row parsing tests from step 1 (`laya_tier`, routed_by "laya");
  - `laya_cleanup.rs` and the old-table test `lead_opens_with_a_leftover_laya_table`;
  - `mnemo2_mcp.rs` `laya-watchdog` (step 5) and `hooks_tests.rs` fixtures.

Don't touch: `src/` (kernel: `route_question.rs` keeps `DEFAULT_MIN_CONFIDENCE_*` until step 4), `RoutingMode` variants, `DispatchRoutingRow`, `route_knn` usage, `laya_learnings.rs`, `routing_settings.rs` (unless a compile error there names a removed field), `route_eval.rs`, `runtime.rs`, `team.rs`, `mnemo2-app/src/mnemo2_mcp.rs`, `tauri.conf.json`, `.gitattributes`.

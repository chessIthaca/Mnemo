# Plan: Code-graph watcher never opens new files, so Rust builds keep their incremental cache

## Goal
On Windows the code-graph watcher learns whether a new entry is a file or a folder without opening it, so compilers writing under a watched project (target/ included) are never disturbed and keep their incremental builds.

## Kind
bug_fixing

## Context
**Symptom.** On Windows, Mnemo's code-graph watcher briefly opens every file created anywhere under the project, `target/` included. The compiler's and linker's renames then fail, and Rust projects Mnemo watches lose their incremental builds.

**Root cause (verified).**
- `src/codegraph/watcher.rs:147` builds the watcher with `notify::recommended_watcher`, which uses `notify::Config::default()`. `watcher.rs:151` watches the whole project root recursively.
- In notify 9.0.0 (`windows.rs:805-825`, `notification_kind`), a `FILE_ACTION_ADDED` notification carries no file attributes in the default, non-extended mode. notify then calls `std::fs::metadata(dir.join(name))` to tell a file from a folder, and on Windows that opens a handle to the new file.
- `is_indexable_path` drops `target/` paths only after notify has already classified the event, so the filter does not prevent the open.

**What notify 9.0.0 offers (no version change needed).**
- `Config::with_windows_extended_information(true)` (`config.rs:228`): uses `ReadDirectoryChangesExW`, so the kind comes from the notification's attributes and nothing is opened. It needs NTFS. On this machine's D: drive (a ReFS Dev Drive, where the projects and TEMP live), `watch()` fails with "Incorrect function. (os error 1)".
- `Config::with_event_kinds(EventKindMask::REMOVE | EventKindMask::ALL_MODIFY)`: `collect_notifications` (`windows.rs:863-869`) drops ADDED notifications before `notification_kind` runs, so nothing is opened.

**Probe results** (a standalone notify 9.0.0 program; the handler blocks on its first event while the probe creates and deletes `b.txt`):

| Config | C: NTFS | D: ReFS Dev Drive |
|---|---|---|
| default | vanished b.txt → `Create(Any)` (the open failed) | same |
| extended | `Create(File)`; every case reported | `watch()` fails: os error 1 |
| no CREATE mask | no opens; an empty new file and a file moved in from outside the tree are NOT reported | no opens; written, empty, moved-in and new-subfolder files all arrive as `Modify(Any)` |

**Decisions.**
- On Windows, try extended notifications first, per watch. If either `RecommendedWatcher::new` or `watch()` fails, fall back to the no-CREATE mask and log one line.
- macOS and Linux keep `Config::default()`: FSEvents can report a new file as a single Create event, so masking Create there would lose new files.
- Losing Create events costs the code graph nothing, as long as some event arrives. Every indexable event triggers one whole-tree incremental pass (`CodeGraph::index(None)`, content-hash gated), not a per-file update.
- Only the code-graph watcher changes. `src/host/memory_watcher.rs` and `src/host/config_watcher.rs` keep notify's defaults: they never see build output, and the memory watcher re-reads its whole corpus on any event.

**Regression test.** `a_new_file_is_never_opened_to_classify_it`, in the `tests` module of `src/codegraph/watcher.rs`, `#[cfg(windows)]`. Without the fix, notify classifies the vanished `b.txt` with `std::fs::metadata`, finds it gone and emits `Create(CreateKind::Any)`, which the test rejects. The test calls the new `watch_without_opening`, so Mnemo's automatic proof cannot compile the pre-fix tree. The red proof is the probe's default row above, which is the same sequence on `Config::default()`.

**Verification.**
- `cargo test -p mnemo --lib codegraph::watcher` (the narrow run)
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`

## Spec changes

### code-index

#### ADDED Requirements

##### Requirement: The code-graph watcher never opens the files it reports
On Windows the code-graph watcher SHALL learn whether a new entry is a file or a folder from the change notification itself and SHALL NOT open any file it is told about. It SHALL ask for extended notifications first; where a volume refuses them (a ReFS Dev Drive, for example) it SHALL watch without create notifications and log one line saying so. On other systems it SHALL keep the notify defaults.

**Why:** The default notify 9 watcher on Windows opens every created file to tell a file from a folder. The code-graph watch covers the whole project, target/ included, so every file the compiler wrote was opened for a moment, which broke its renames and threw away incremental builds. Watching fewer folders was rejected because a recursive Windows watch cannot exclude subfolders; a newer notify was not needed because 9.0.0 has both switches.

**Decisions:**
- Extended notifications first, per watch: on NTFS they keep every event.
- No create notifications as the fallback: on a ReFS Dev Drive every new file still arrives as a modify; on NTFS it would miss empty and moved-in files.
- macOS and Linux keep the defaults, because FSEvents can report a new file as one create event.
- Memory and config watchers keep the defaults: they never see build output.

###### Scenario: A file that is gone before its event is read
- **WHEN** a file is created and deleted in a watched project before the watcher handles its create notification
- **THEN** the watcher never reports it as a create of unknown kind, which is what opening a missing file produces
- **AND** the watcher still reports a change for that file

###### Scenario: A volume refuses extended notifications
- **WHEN** the project is on a ReFS Dev Drive
- **THEN** the watch starts without create notifications and logs one line saying so
- **AND** a new file written there still triggers an incremental pass

### code-index

#### MODIFIED Requirements

##### Requirement: The graph survives a restart and re-derives on drift
The code graph SHALL persist in `<root>/.coding/codegraph.db` and SHALL survive a restart without a full re-parse. Each pass SHALL prune the rows of deleted files, replace one changed file's symbols and refs in a single transaction, and re-resolve call and import edges from the stored refs so a symbol that moved is re-pointed without re-parsing unchanged files. The OS watcher SHALL trigger one debounced incremental pass for every create, modify and remove event it receives, and a new file SHALL trigger that pass even where the watch receives no create notifications, through the modify event its write produces. A watcher or pass failure SHALL be logged and skipped rather than fatal; an inline index repair SHALL record one structured staleness line per stale file instead of only a count.

**Why:** A graph that is thrown away on every start makes the first symbol question of every session slow, and the cross-file edges are derived data that can be recomputed from stored refs far more cheaply than by parsing the tree again. A debounced watcher keeps a working tree's graph current while the user types, but it must never be able to break the session, so its failures are diagnostics. The staleness log exists because a bare reindexed-N-stale-files count cannot answer why files went stale; the log is what makes a recurring drift diagnosable.

###### Scenario: A restart
- **WHEN** Mnemo2 is restarted on an indexed project
- **THEN** symbol questions are answered from the stored graph without a full re-parse

###### Scenario: A changed file
- **WHEN** one file changes
- **THEN** the pass replaces its symbols and refs in one transaction
- **AND** callers in unchanged files point at the re-derived symbols

###### Scenario: A deleted file
- **WHEN** a file is removed from the tree
- **THEN** the pass prunes its rows

###### Scenario: A new file without create notifications
- **WHEN** a source file is written in a project whose watch receives no create notifications
- **THEN** one incremental pass indexes it

###### Scenario: The watcher fails
- **WHEN** the file watcher or an incremental pass fails
- **THEN** the failure is logged and the session continues

## Steps
- [x] 1. **Build the code-graph watcher so it never opens the files it reports** Intent: `GraphWatcher::spawn` gets its OS watcher from one new function. On Windows, that function never lets notify open a created file. Behaviour on other systems is unchanged. Files: `src/codegraph/watcher.rs` only. Contract (exact names): ```rust /// Start an OS watch on `path` that never opens the files it reports. /// (doc: why — notify's default Windows mode opens each created file /// to classify it, which breaks compilers' renames under target/) pub fn watch_without_opening<F>( handler: F, path: &Path, mode: RecursiveMode, ) -> notify::Result<RecommendedWatcher> where F: notify::EventHandler + Clone; #[cfg(windows)] fn extended_config() -> notify::Config // Config::default().with_windows_extended_information(true) #[cfg(windows)] fn no_create_config() -> notify::Config // Config::default().with_event_kinds(EventKindMask::REMOVE | EventKindMask::ALL_MODIFY) ``` Rules: - Windows (`#[cfg(windows)]` branch): 1. Call `RecommendedWatcher::new(handler.clone(), extended_config())`, then `.watch(path, mode)`. If both succeed, return that watcher. 2. If either call fails, drop the failed watcher and `eprintln!` exactly one line: `codegraph: extended watch notifications unavailable for {path} ({error}); watching without create notifications`. 3. Then call `RecommendedWatcher::new(handler, no_create_config())` and `.watch(path, mode)`, and return that result. Its error propagates unchanged, so `GraphWatcher::spawn` keeps returning `Err` when no watch can start. - Not Windows: `RecommendedWatcher::new(handler, notify::Config::default())` plus `.watch(path, mode)`, which is today's behaviour. - In `GraphWatcher::spawn`, replace the `notify::recommended_watcher(...)` call and the `watcher.watch(&root, RecursiveMode::Recursive)?` line with one `watch_without_opening(move |res| { let _ = tx.send(res); }, &root, RecursiveMode::Recursive)?` call. Nothing else in `spawn` or `debounce_loop` changes. - `is_change_kind` stays as it is: Create is still accepted on NTFS, macOS and Linux. - Add a short paragraph to the module doc comment at the top: why the watcher never lets notify open files, and the extended-then-no-create order. Traps: - `RecommendedWatcher::new` consumes the handler even when it fails, which is why `F: Clone`. The closure in `spawn` captures only the tokio `UnboundedSender`, which is `Clone`, so the closure is `Clone` too. - `EventKindMask` and `Config` are exported at the `notify` crate root (`notify::EventKindMask`, `notify::Config`). - Keep the two config helpers `#[cfg(windows)]`, so clippy reports no dead code on other systems. Tests that use them are `#[cfg(windows)]` too. - TEMP on the dev machine is on ReFS, so local test runs take the fallback path, while Windows CI on NTFS takes the extended path. Every test must pass on both. - Do not call `notify::recommended_watcher` anywhere in this file. Tests (in the existing `#[cfg(test)] mod tests` of `src/codegraph/watcher.rs`): 1. `a_new_file_is_never_opened_to_classify_it`: `#[cfg(windows)]`, plain `#[test]`, the regression test. - Handler: a `std::sync::mpsc::Sender<notify::Result<notify::Event>>` plus a gate `Arc<Mutex<Option<mpsc::Receiver<()>>>>`. On each call it sends the event. On the first call only, it `take()`s the gate receiver and waits on it with `recv_timeout` of 10 s. Cloning this handler shares the gate, so only one event ever blocks. - Build the watcher with `watch_without_opening(handler, dir, RecursiveMode::Recursive)` on a `tempdir()`. - Write `a.txt`, then wait up to 10 s for the first event; panic if none arrives. notify's thread is now blocked in the handler. - Write `b.txt`, remove `b.txt`, then release the gate. - Drain events for 2 s. - Assert that at least one event names `b.txt`, so the watcher still reports the file. - Assert that no event naming `b.txt` has kind `EventKind::Create(CreateKind::Any)`, and comment why: that kind is what notify emits when it opened the path to classify it and found it gone. 2. `the_fallback_watch_still_reports_a_new_file`: `#[cfg(windows)]`. - Build `RecommendedWatcher::new(handler, no_create_config())` directly and watch a `tempdir()`. - Write `c.txt`. - Assert that an event naming `c.txt` arrives within 10 s and that no event is a `Create`. 3. The existing `watcher_reindexes_on_new_source_file`, `watcher_reindexes_on_new_coding_artifact` and `watcher_spawns_and_indexes_outside_runtime` pass unchanged. Done checklist: - `cargo test -p mnemo --lib codegraph::watcher` passes, including both new tests on Windows. - `cargo clippy --workspace --all-targets` reports nothing new. - `cargo test --workspace --no-fail-fast` passes. - Commit on your branch. Don't touch: `src/host/memory_watcher.rs`, `src/host/config_watcher.rs`, `Cargo.toml` and `Cargo.lock` (no dependency change).

## Bug
On Windows the code-graph watcher briefly opens every file created anywhere under the project, target/ included, so compiler and linker renames fail and Rust projects Mnemo watches lose their incremental builds.

## Regression test
a_new_file_is_never_opened_to_classify_it

## Decisions
- 2026-12-22: no spec impact: src/host/config_watcher.rs and src/host/memory_watcher.rs are only named under Don't touch; the config-files and memory-search behaviour does not change.
- 2026-12-22: src/codegraph/watcher.rs joins WINDOWS_CFG_FILES in tests/integration/policy.rs (kept sorted by path) with the reason "notify's default Windows watcher opens each created file to classify it; the code-graph watch asks for extended notifications or drops create notifications instead". The step may touch tests/integration/policy.rs for that one entry only. The code really differs by platform: the non-Windows branch keeps Config::default(), and the Windows tests cannot run elsewhere.

## Progress
- 2026-12-22 step 1 done: step 1 merged: watchNoOpen01 (watchNoOpen01) on deepseek-flash, merge commit 81e9f1e8; review: Step 1 is done as specified at tip bacbb32c. `watch_without_opening` asks for extended Windows notifications first. On a failure in `new()` or `watch()` it logs one line and falls back to a watch without create notifications. Other systems keep `Config::default()`. `GraphWatcher::spawn` builds its watcher through it, and nothing else in spawn or debounce_loop changed. The two Windows tests carry the plan's names. The deterministic regression test gates notify's thread while b.txt is created and removed, and rejects Create(Any). The one WINDOWS_CFG_FILES entry follows the recorded plan decision. All worker-scope checks passed on the tip, plus the lead's narrow run on ReFS. No findings.

On Windows the code-graph watcher learns whether a new entry is a file or a folder without opening it, so compilers writing under a watched project (target/ included) are never disturbed and keep their incremental builds.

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

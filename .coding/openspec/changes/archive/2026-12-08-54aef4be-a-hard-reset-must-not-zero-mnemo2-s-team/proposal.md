A crash or power loss at any moment leaves Mnemo2's team ledger loadable: either the new ledger or the previous one. The other Mnemo state files sync their data before they replace the old file.

ROOT CAUSE. `TeamPersistence::save` (src-tauri/src/mnemo2/team/persistence.rs:296-342) writes `team.json.<pid>.<seq>.tmp` with `std::fs::write` and renames it over `team.json` without `sync_all`. NTFS journals the rename (metadata), but the file's data blocks may still be only in the cache. On a hard reset the rename survives and the data does not, which leaves a file of the right length full of zeros. After every successful save, `save` also deletes `team.json.bak` (line 326, "the replaced ledger makes it redundant"), so `load` (:259-294, which already falls back to the backup on a decode error) had nothing to fall back to. Transcript files (`write_transcripts`, :384-402) use the same unsynced write-then-rename. The same pattern recurs across the code base (`std::fs::write(&temp…)` then `rename`): src-tauri/src/mnemo2/project.rs `write_json` :471 (lead.json, preferences.json; it keeps a .bak but never syncs), team/check_queue.rs :164, team/mutation_sweep.rs :239, src/app/plan_board.rs :1881 (board.json and plan files), src/app/backlog.rs :1136.

THE FIX (decided).
- A new always-compiled module `src/durable.rs` in the `mnemo` crate (`pub mod durable;` in src/lib.rs with no feature gate, so the kernel,headless example build still compiles) provides `pub fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()>`: create/truncate, `write_all`, `sync_all`, close. It also provides `pub fn sync_parent_dir(path: &Path)`, best-effort: on Unix it opens the parent directory and calls `sync_all`, ignoring errors; on Windows it is a no-op, since NTFS journals the rename.
- `TeamPersistence::save` writes its temp with `write_synced`. Before replacing `team.json`, it preserves the current ledger as `team.json.bak` through a hard link to a unique temp name, then renames that over `team.json.bak`. When `hard_link` fails (a filesystem without links), it copies and syncs instead. Then it renames the temp over `team.json` and calls `sync_parent_dir`. A successful save no longer deletes the backup, so the backup is always the previous good ledger. A failed backup step must not fail the save: it logs and continues. Losing the backup is better than losing the save.
- `TeamPersistence::load`: when `team.json` does not decode and `team.json.bak` does, it renames the damaged primary aside as `team.json.corrupt` (replacing an older one; the bytes are never deleted), logs one line naming both files, and loads the backup. The next save writes a fresh primary. When neither decodes, the load still fails as today: the worker-lifecycle rule that corruption never becomes an empty team stays.
- Transcript temps in `write_transcripts` use `write_synced` too.
- Step 2 applies `write_synced` to the other writers listed above. Their recovery rules stay as they are.

REGRESSION TEST. `a_zeroed_ledger_loads_from_the_backup` in src-tauri/src/mnemo2/team/tests/ledger_tests.rs:
- Save team A (one worker), then team B (two workers) through `TeamPersistence::save`.
- Overwrite `team.json` with as many zero bytes as it holds.
- `load()` must return team A, `team.json.corrupt` must hold the zeros, and a following save of B must load back as B.
- Today it fails: `save` deleted `team.json.bak`, so `load()` returns Err("could not decode …").
- Data reaching the platter cannot be unit-tested; review checks the `sync_all` calls.

CONSTRAINTS.
- Find code with Mnemo's search, search_read and graph_*, not grep.
- `#![deny(warnings)]` in both crates, and clippy must stay clean.
- Two TeamPersistence instances may share one state dir ("Open anyway"), so every temp name stays unique per write (pid + SAVE_SEQUENCE), as today.
- `sweep_stale_temps` must also sweep the backup's temp names (`team.json.bak.*.tmp`).
- The existing test `interrupted_ledger_replacement_recovers_the_backup` (ledger_tests.rs:524) asserts `!backup.exists()` after a replacement save. That assertion encodes the bug and changes to "the backup holds the previous ledger". Its corruption check stays, run after removing the backup: with no backup, corruption must still fail the load.

COMMANDS.
- `cargo test -p mnemo-app --features mnemo2 --lib -- mnemo2::team::tests::ledger_tests`
- `cargo test -p mnemo --lib durable`
- `cargo check -p mnemo --no-default-features --features kernel,headless --example second_consumer`
- The full checks.toml worker commands.

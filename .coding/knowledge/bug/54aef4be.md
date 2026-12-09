+++
title = "A hard reset must not zero Mnemo2's team ledger: sync before replace, keep the previous ledger as backup"
created = "2026-12-08"
evidence = "Plan 54aef4be closed after merges 184e9b2f and 60211ad0. The regression proof was red without the fix. Live check on the rebuilt app: team.json.bak had the same sha1 as the pre-save ledger."
commit = "b7f672ce1784a2b9fd9bca9a9f495773abccb415"
+++

Symptom: After a hard reboot on 2026-12-08, .coding/mnemo2/team.json was 431 KB of zero bytes and team.json.bak did not exist. Mnemo2 refused to open the project ("could not decode … team.json: expected value at line 1 column 1"), and every worker record was lost. A worker's uncommitted check_run.rs in its pool checkout was zeroed the same way.

Root cause:
- `TeamPersistence::save` (src-tauri/src/mnemo2/team/persistence.rs) wrote its temp with `std::fs::write` and renamed it over team.json without `sync_all`.
- NTFS journals the rename but not the file's data. After a hard reset the rename survived and the data blocks did not, leaving a right-length file of zeros.
- After every successful save, `save` also deleted team.json.bak as "redundant", so `load` had no backup to fall back to.
- The same unsynced write-then-rename pattern was in the transcript writer and in other state writers: project.rs write_json, check_queue.rs, mutation_sweep.rs, plan_board.rs save_board and backlog.rs.

Fix:
- New ungated module `mnemo::durable` (src/durable.rs):
  - `write_synced` creates the file, writes it, then calls `sync_all`.
  - `sync_parent_dir` syncs the parent directory, best-effort, on Unix; on Windows it does nothing.
- `save` writes its temp with `write_synced`. It then keeps the replaced ledger as team.json.bak through a hard link to a unique temp name, renamed over the .bak, falling back to a synced copy where links are unavailable. Then it renames the temp over team.json and syncs the parent directory. A failed backup step logs and does not fail the save.
- `load` reads and decodes separately:
  - A read error fails the load and touches nothing.
  - An undecodable primary with a decodable backup is renamed to team.json.corrupt, and the backup is loaded.
  - When neither decodes, the load fails and no file changes.
- Transient Windows sharing and lock violations (raw OS error 32/33) are retried, compared without `cfg(windows)`.
- The five other state writers sync their temps through `write_synced` before their unchanged renames.
- Verified live on the rebuilt app: after a save, team.json.bak was byte-identical to the ledger it replaced.

Regression test: a_zeroed_ledger_loads_from_the_backup (src-tauri/src/mnemo2/team/tests/ledger_tests.rs). It saves team A and then team B, zeroes team.json, and expects load() to return team A, with team.json.corrupt holding the zeros. Before the fix, load returned "could not decode".

The about 12 further temp+rename writers that did not sync (config, knowledge records/index, remote pairing, shared service, run_file, workbench, window_geometry, laya_learnings, trace, trace_view, scaffold) were fixed on 2026-12-09 by plan 2936814b. A policy ratchet, replace_writers_sync_their_temp_before_the_rename, now guards that class; see the BUG "A hard reset must not zero the remaining state files".

Plan file: .coding/plans/54aef4be.md.

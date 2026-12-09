# Plan: A hard reset must not zero Mnemo2's team ledger: sync before replace, keep the previous ledger as backup

## Goal
A crash or power loss at any moment leaves Mnemo2's team ledger loadable: either the new ledger or the previous one. The other Mnemo state files sync their data before they replace the old file.

## Kind
bug_fixing

## Context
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

## Acceptance scenarios
- cargo test a_zeroed_ledger_loads_from_the_backup fails on today's code (load returns 'could not decode') and passes after step 1.
- After two saves, .coding/mnemo2/team.json.bak exists and decodes as the ledger before the last save.
- Every replacing write in persistence.rs, project.rs write_json, check_queue.rs, mutation_sweep.rs, plan_board.rs and backlog.rs syncs its temp file before the rename.

## Spec changes

### worker-lifecycle

#### MODIFIED Requirements

##### Requirement: A worker is a persisted record with one lifecycle status
Every worker SHALL be one record in the project's `team.json` ledger, and each record SHALL carry exactly one lifecycle status from the fixed set: `dispatching`, `working`, `needs_you`, `idle`, `paused`, `interrupted`, `completed`, `stopped`, `failed`, `in_review`, `fixing`, `merging`, `merged`, `conflict`, `cancelled`. Whether a worker has work in progress SHALL be answered from that status through one shared predicate, so the MCP summaries, the snapshot's counters and the machine-wide overview cannot count the same team differently. A record written by an older Mnemo SHALL load with defaults for every field it predates. Every save SHALL write the new ledger to disk before it replaces `team.json` and SHALL keep the ledger it replaces as `team.json.bak`. A `team.json` that cannot be decoded SHALL be kept aside as `team.json.corrupt` and the team loaded from `team.json.bak`; only when neither decodes SHALL the load fail, never starting from an empty team.

**Why:** On 2026-12-08 a hard reboot left team.json as 431 KB of zero bytes: the save renamed its unsynced temp over the ledger, NTFS kept the rename but not the data, and the save had deleted team.json.bak because it considered the backup redundant. Mnemo2 refused the project and every worker record was lost. Syncing before the replace closes the window, and keeping the previous ledger as the backup turns any remaining damage into the loss of one save instead of the whole team. Writing a journal of record changes was rejected as far larger than the problem; refusing the load without a backup is kept, because an empty team would orphan every checkout.

**Decisions:**
- The backup is a hard link to the replaced ledger (a synced copy where links are unavailable), so keeping it costs no extra write of the ledger's bytes.
- A failed backup step logs and lets the save succeed: losing the backup is better than losing the save.
- A damaged primary is renamed to team.json.corrupt, never deleted, so a human can still inspect it.

###### Scenario: A dispatched worker is in the ledger
- **WHEN** the lead dispatches a worker
- **THEN** a record exists in `team.json` with status `dispatching`, its branch and its tier
- **AND** the Mission Control list shows it without a reload of the project

###### Scenario: An older ledger still loads
- **WHEN** a `team.json` written before a field existed is loaded
- **THEN** every record decodes with that field's default
- **AND** no worker is dropped from the team

###### Scenario: A busy worker is counted once
- **WHEN** a summary counts the workers with work in progress
- **THEN** it counts the statuses the shared predicate reports
- **AND** the snapshot's active count agrees with it

###### Scenario: A zeroed ledger loads from the backup
- **WHEN** two saves have run
- **WHEN** team.json is then overwritten with zero bytes
- **THEN** the team loads as it was after the first save
- **AND** the zeroed file is kept as team.json.corrupt

###### Scenario: No usable backup still refuses
- **WHEN** team.json cannot be decoded
- **WHEN** no team.json.bak decodes
- **THEN** the load fails and no file is changed

### worker-lifecycle

#### MODIFIED Requirements

##### Requirement: A worker is a persisted record with one lifecycle status
Every worker SHALL be one record in the project's `team.json` ledger, and each record SHALL carry exactly one lifecycle status from the fixed set: `dispatching`, `working`, `needs_you`, `idle`, `paused`, `interrupted`, `completed`, `stopped`, `failed`, `in_review`, `fixing`, `merging`, `merged`, `conflict`, `cancelled`. Whether a worker has work in progress SHALL be answered from that status through one shared predicate, so the MCP summaries, the snapshot's counters and the machine-wide overview cannot count the same team differently. A record written by an older Mnemo SHALL load with defaults for every field it predates. Every save SHALL write the new ledger to disk before it replaces `team.json` and SHALL keep the ledger it replaces as `team.json.bak` whenever that backup step succeeds; a backup step that fails SHALL be logged and SHALL NOT fail the save. When `team.json` cannot be decoded and `team.json.bak` can, the damaged file SHALL be kept aside as `team.json.corrupt` and the team loaded from `team.json.bak`; when neither decodes, the load SHALL fail without changing any file, never starting from an empty team.

**Why:** On 2026-12-08 a hard reboot left team.json as 431 KB of zero bytes: the save renamed its unsynced temp over the ledger, NTFS kept the rename but not the data, and the save had deleted team.json.bak because it considered the backup redundant. Mnemo2 refused the project and every worker record was lost. Syncing before the replace closes the window, and keeping the previous ledger as the backup turns any remaining damage into the loss of one save instead of the whole team. Writing a journal of record changes was rejected as far larger than the problem; refusing the load without a backup is kept, because an empty team would orphan every checkout.

**Decisions:**
- The backup is a hard link to the replaced ledger (a synced copy where links are unavailable), so keeping it costs no extra write of the ledger's bytes.
- A failed backup step is logged and the save still succeeds: losing the backup is better than losing the save.
- A damaged primary is renamed to team.json.corrupt only when the backup decodes, and never deleted, so a human can still inspect it; with no usable backup nothing is touched.

###### Scenario: A dispatched worker is in the ledger
- **WHEN** the lead dispatches a worker
- **THEN** a record exists in `team.json` with status `dispatching`, its branch and its tier
- **AND** the Mission Control list shows it without a reload of the project

###### Scenario: An older ledger still loads
- **WHEN** a `team.json` written before a field existed is loaded
- **THEN** every record decodes with that field's default
- **AND** no worker is dropped from the team

###### Scenario: A busy worker is counted once
- **WHEN** a summary counts the workers with work in progress
- **THEN** it counts the statuses the shared predicate reports
- **AND** the snapshot's active count agrees with it

###### Scenario: A zeroed ledger loads from the backup
- **WHEN** two saves have run
- **WHEN** team.json is then overwritten with zero bytes
- **THEN** the team loads as it was after the first save
- **AND** the zeroed file is kept as team.json.corrupt

###### Scenario: No usable backup still refuses
- **WHEN** team.json cannot be decoded
- **WHEN** no team.json.bak decodes
- **THEN** the load fails and no file is changed

## Steps
- [x] 1. **The team ledger and its transcripts sync before they replace the old file, and the previous ledger stays as the backup.** Intent: no crash can leave Mnemo2 without a loadable ledger. The fix is exactly the one in the plan context. Files: - src/durable.rs (new) - src/lib.rs (one `pub mod durable;` line, ungated) - src-tauri/src/mnemo2/team/persistence.rs (`save`, `write_transcripts`, `load`, `sweep_stale_temps`, and the doc comments that say the backup is redundant) - src-tauri/src/mnemo2/team/tests/ledger_tests.rs Contract: - `pub fn write_synced(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()>` - `pub fn sync_parent_dir(path: &std::path::Path)` in `mnemo::durable` Rules: - Order in `save`: 1. write the transcripts (synced) 2. write the ledger temp (synced) 3. preserve the current team.json as team.json.bak (hard link to a unique `team.json.bak.<pid>.<seq>.tmp`, then rename it over team.json.bak; fall back to copy plus sync when the link fails; on any failure log and go on) 4. rename the temp over team.json 5. call `sync_parent_dir` - Never remove team.json.bak after a successful save. - `load` keeps a damaged primary aside as team.json.corrupt only when the backup decodes. When neither decodes, return the error and touch nothing. - Keep `retry_io` around each file operation, as today. Tests: - `a_zeroed_ledger_loads_from_the_backup` (the regression test; see context). Write it first, and see it fail on today's code. - `a_save_keeps_the_previous_ledger_as_backup`: after saves A then B, team.json.bak decodes as A. - `a_failed_backup_step_does_not_fail_the_save`: for example, make team.json.bak a directory so the rename over it fails. The save still succeeds and team.json is B. - `write_synced_writes_the_bytes` in src/durable.rs. - Update `interrupted_ledger_replacement_recovers_the_backup` as the context says. Traps: - On Windows, `rename` over an existing file works through std (MoveFileEx with REPLACE_EXISTING). - `hard_link` fails when the target exists, so always link to a fresh unique temp name. - Do not decode team.json inside `save` to decide whether to back it up: that is too slow for every save. Done: - The commands in the context pass. - run_checks passes. Don't touch: project.rs, check_queue.rs, mutation_sweep.rs, plan_board.rs, backlog.rs (step 2).
- [x] 2. **The other Mnemo state writers sync their data before they rename.** Dispatch after step 1 has merged; it uses step 1's `mnemo::durable::write_synced`. Intent: the same hard reset cannot zero lead.json, preferences.json, the check queue, the mutation sweep queue, board.json, plan files or backlog.jsonl. Files: - src-tauri/src/mnemo2/project.rs (`write_json` :471) - src-tauri/src/mnemo2/team/check_queue.rs (:164) - src-tauri/src/mnemo2/team/mutation_sweep.rs (:239) - src/app/plan_board.rs (the temp write at :1881) - src/app/backlog.rs (the temp write at :1136) Rules: - Replace only the `std::fs::write(&temp/&tmp, …)` call that precedes each rename with `mnemo::durable::write_synced` (`crate::durable::write_synced` inside the mnemo crate). Keep every error message, backup rule and rename as it is. - Call `sync_parent_dir` after each rename. - Behaviour is otherwise byte-identical. Existing tests must pass unchanged. Tests: - No new behaviour, so no new test is required beyond the existing suites. - Add `write_json_leaves_no_temp_and_a_backup` in project.rs only if no existing test covers write_json's temp cleanup. Done: - `cargo test -p mnemo --lib app::plan_board` and `cargo test -p mnemo --lib app::backlog` pass. - `cargo test -p mnemo-app --features mnemo2 --lib -- mnemo2::project mnemo2::team::check_queue mnemo2::team::mutation_sweep` passes. - run_checks passes. Don't touch: persistence.rs, src/durable.rs.
- [x] 3. **Lead: verify on the rebuilt app.** No code. Files exercised: src-tauri/src/mnemo2/team/persistence.rs and src/durable.rs, through the rebuilt app. 1. After steps 1-2 merge, run the lead check. 2. Rebuild Mnemo2 (`npm run rebuild:mnemo2`, coordinating with other sessions). 3. Dispatch or update any worker so the ledger saves, and confirm that .coding/mnemo2/team.json.bak exists and decodes as the previous ledger. 4. Tick this step with plan_step_done.

## Bug
After a hard reboot on 2026-12-08, .coding/mnemo2/team.json was 431 KB of zero bytes and team.json.bak did not exist, so Mnemo2 refused to open the project ("could not decode … team.json: expected value at line 1 column 1") and every worker record was lost. A worker's uncommitted check_run.rs in its pool checkout was zeroed the same way.

## Regression test
a_zeroed_ledger_loads_from_the_backup

## Decisions
- 2026-12-08: no spec impact: Beyond the worker-lifecycle delta, no specified behaviour changes: persistence.rs is listed under tier-ladder but this plan changes only how the ledger reaches disk, not tiers; project.rs (project-lifecycle), check_queue.rs (check-runs), plan_board.rs (plan-board, worker-brief) and backlog.rs (backlog) only gain an fsync before their existing rename, with identical contents, backups and errors.
- 2026-12-08: spec drift d2 fixed: The requirement text now says a backup step that fails is logged and does not fail the save, and the decision was reworded to match. The rule and the decision now agree, and the write-time drift preview no longer lists this conflict.
- 2026-12-08: spec drift d1 waived: The quoted scenario stays on purpose, because it is correct. The conflict was in the requirement text, which has been reworded: the damaged team.json moves to team.json.corrupt only when team.json.bak decodes, and when neither decodes the load fails without changing any file. The code matches (persistence.rs load, and the test an_unreadable_ledger_fails_the_load_and_touches_nothing). The write-time drift preview no longer lists this conflict.
- 2026-12-08: spec drift d3 waived: False positive created by the revised_because mechanism. Mnemo writes the "Superseded during plan" Decisions line itself, and it quotes only the first ~200 characters of the earlier version. That opening is unchanged in the revised requirement: the revision replaced only the save/backup and load sentences. So the archive line truthfully records the earlier version and does not mark the current opening sentence as rejected.

## Interfaces
- 2026-12-08: `mnemo::durable` (src/durable.rs, ungated `pub mod durable;` in src/lib.rs) is created by step 1 and exports `pub fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()>` and `pub fn sync_parent_dir(path: &Path)`. Step 2 only calls them and never edits src/durable.rs or persistence.rs.

## Progress
- 2026-12-08 step 1 done: step 1 merged: ledgerSync01 (ledgerSync01) on claude-code/opus, merge commit 184e9b2f; review: Delta review at 78bbabe1 (fix round 3): the open platform-policy finding is closed exactly as prescribed — cfg-free platform-neutral 32/33 retry with named constants and the Unix no-op rationale, retry_io pub(super) for the test, and a deterministic always-running test replacing the never-running cfg(windows) share_mode test. All six findings terminal; nothing open. Follow-up audit ledgAudit03 (verified at the exact tip) and my independent re-derivation from the raw diff agree on every material claim. Merge once the exact-tip workspace checks and the regression proof pass; watch stale_base 19 for merge conflicts.
- 2026-12-08: 2026-12-08: Step 1 merged as 184e9b2f (ledgerSync01, claude-code/opus) after the full gate set: exact-tip checks green, delta review adjudicated with audit ledgAudit03 linked (the follow-up audit ran on glm-5.3 after its opus agent never launched; reauditLedger02 was the opus audit of the substantive change), regression proof red-without-fix confirmed for a_zeroed_ledger_loads_from_the_backup, all six findings terminal (the cfg-windows platform-policy finding fixed in 78bbabe1). The merge joined the 19 drifted lead commits cleanly; step 3's lead check covers the combined tree. Step 2 (other state writers) dispatched as stateSync01 on the routine tier from the post-merge tip.
- 2026-12-08 step 2 done: step 2 merged: stateSync01 (stateSync01) on deepseek-flash, merge commit 60211ad0; review: Step 2 implemented exactly to spec: all five plan-listed state writers (project.rs write_json, check_queue.rs SavedQueue::write, mutation_sweep.rs Shared::write, plan_board.rs save_board, backlog.rs persist_with_permitted_removals) now sync their temp via write_synced before the replacing rename and sync the parent directory after it, with every error message, backup rule and rename byte-identical. The one interpretation — a single sync_parent_dir after write_json's final rename rather than after each of its three same-directory renames — is sound and documented. New deterministic test write_json_leaves_no_temp_and_a_backup fills the gap the step flagged. Checks green at the exact tip 4cbc2396. Residual (out of plan scope, not a defect here): my sweep found ~12 further unsynced temp+rename replace writers (config, knowledge records/index, remote pairing, shared service, run_file, workbench, window_geometry, laya_learnings, trace, scaffold) — recorded as follow-up material.
- 2026-12-08: 2026-12-08: Step 2 merged as 60211ad0 (stateSync01, deepseek-flash, routine tier) — light review (54 changed lines), no findings, full battery green at tip 4cbc2396 with all four commands run by the worker. Plan now 2/3; only step 3 (lead verification) remains: lead check running at the merged tip, then npm run rebuild:mnemo2 (coordinating with other sessions), then trigger a ledger save and confirm .coding/mnemo2/team.json.bak exists and decodes as the previous ledger. Review-sweep discovery, out of plan scope and recorded as a BUG memory for a possible follow-up plan: ~12 further unsynced temp+rename replace writers (config/mod.rs, memory/knowledge.rs, memory/knowledge_index.rs, remote/pairing.rs, host/shared_service.rs, project/scaffold.rs, provider/trace.rs, workbench.rs, team/remote.rs, run_file.rs, window_geometry.rs, laya_learnings.rs, plus trace_view.rs's tmp rename).
- 2026-12-08 step 3 done: On the rebuilt app, a ledger save (team_delete of ledgAudit03) left team.json.bak byte-identical to the 5-worker ledger it replaced (hard link, old mtime kept), team.json decoding with 4 workers and no temp files left. The lead check at 60211ad0 passed 7/7 over both steps.

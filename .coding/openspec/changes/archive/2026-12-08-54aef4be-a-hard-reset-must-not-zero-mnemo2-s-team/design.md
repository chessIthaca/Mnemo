## Decisions

- 2026-12-08: no spec impact: Beyond the worker-lifecycle delta, no specified behaviour changes: persistence.rs is listed under tier-ladder but this plan changes only how the ledger reaches disk, not tiers; project.rs (project-lifecycle), check_queue.rs (check-runs), plan_board.rs (plan-board, worker-brief) and backlog.rs (backlog) only gain an fsync before their existing rename, with identical contents, backups and errors.
- 2026-12-08: spec drift d2 fixed: The requirement text now says a backup step that fails is logged and does not fail the save, and the decision was reworded to match. The rule and the decision now agree, and the write-time drift preview no longer lists this conflict.
- 2026-12-08: spec drift d1 waived: The quoted scenario stays on purpose, because it is correct. The conflict was in the requirement text, which has been reworded: the damaged team.json moves to team.json.corrupt only when team.json.bak decodes, and when neither decodes the load fails without changing any file. The code matches (persistence.rs load, and the test an_unreadable_ledger_fails_the_load_and_touches_nothing). The write-time drift preview no longer lists this conflict.
- 2026-12-08: spec drift d3 waived: False positive created by the revised_because mechanism. Mnemo writes the "Superseded during plan" Decisions line itself, and it quotes only the first ~200 characters of the earlier version. That opening is unchanged in the revised requirement: the revision replaced only the save/backup and load sentences. So the archive line truthfully records the earlier version and does not mark the current opening sentence as rejected.

## Interfaces

- 2026-12-08: `mnemo::durable` (src/durable.rs, ungated `pub mod durable;` in src/lib.rs) is created by step 1 and exports `pub fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()>` and `pub fn sync_parent_dir(path: &Path)`. Step 2 only calls them and never edits src/durable.rs or persistence.rs.

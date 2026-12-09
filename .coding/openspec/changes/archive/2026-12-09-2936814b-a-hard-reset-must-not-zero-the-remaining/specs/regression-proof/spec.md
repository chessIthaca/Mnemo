## ADDED Requirements

### Requirement: A temp that replaces a live file is synced before the rename
Every writer that replaces a state file by renaming a temp file over it SHALL sync the temp's data to disk before the rename, and SHALL sync the parent directory after a successful rename where the platform supports it. The policy ratchet in tests/integration/policy.rs MUST fail on a production line that writes a temp named tmp, temp, tmp_path or temp_path with fs::write, and on a production file that renames such a temp without any write_synced or sync_all call.

**Why:** A rename is journaled metadata, but the renamed file's data may still sit only in the OS cache, so after a hard reset the rename survives and the data does not, leaving a right-length file of zero bytes. This zeroed team.json on 2026-12-08, and twelve more writers had the same shape. A behaviour test cannot see a missing sync, so the rule is held by a source ratchet that fails on the pattern; a fixed list of sites was rejected because it would miss the next writer of the same shape.

**Decisions:**
- Writers that open their temp privately (mode 0o600, restricted before the bytes land) keep that code and call sync_all after the last write instead of mnemo::durable::write_synced, which would drop the mode.
- sync_parent_dir is best effort and does nothing on Windows, where NTFS journals the rename itself.

#### Scenario: An unsynced temp write fails the ratchet
- **WHEN** a production file writes `fs::write(&tmp, ...)` and renames the temp over a live file
- **THEN** replace_writers_sync_their_temp_before_the_rename fails and names the file and line

#### Scenario: A synced writer passes
- **WHEN** the temp is written with mnemo::durable::write_synced, or with sync_all after its last write, before the rename
- **THEN** the ratchet passes


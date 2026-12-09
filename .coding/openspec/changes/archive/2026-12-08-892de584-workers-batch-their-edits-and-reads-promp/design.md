## Decisions

- 2026-12-06: added step 4 (Integration check) because steps 1 and 2 ran in parallel

## Interfaces

- 2026-12-06: Step 1 owns src/agent/prompt.rs and src/tool/agent/multi_edit.rs; step 2 owns src/tool/agent/file_edit.rs. No shared files, so they can run in parallel.
- 2026-12-06: The nudge text starts with SAME_FILE_STREAK_NOTE_PREFIX = "NOTE: second single edit to " (file_edit.rs, pub(crate) const).

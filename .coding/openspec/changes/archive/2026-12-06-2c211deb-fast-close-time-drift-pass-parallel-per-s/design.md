## Decisions

- 2026-12-06: no spec impact: runtime.rs only changes the reasoning effort the drift checker requests; no lead-session behaviour changes. The plan-board change is covered by its delta; worker-brief is untouched.
- 2026-12-06: added step 3 (Integration check) because steps 1 and 2 ran in parallel

## Interfaces

- 2026-12-06: Step 1 owns src/ (drift.rs, plan_board.rs); step 2 owns src-tauri/src/mnemo2/runtime.rs. They share no file and run in parallel.

+++
title = "plan_update rewrites board.json only for delta/section edits, so other new entry fields are lost"
created = "2026-12-03"
evidence = "Test plan_update_spec_impact_exempts_added_steps failed (left None) until the save condition was extended."
+++

In `PlanBoard::update_with_sections` (src/app/plan_board.rs) the mutated `BoardEntry` reaches `board.json` only inside `if deltas_changed || sections_changed`, the block that rewrites `stored.spec_deltas` and `stored.sections`. Mutating any other entry field there (e.g. `entry.no_spec_impact`) is lost unless the new field is added to that condition and assigned onto `stored`. Symptom: the gate inside the same call sees the value and accepts the update, but `board.get(id)` right after returns None. Fix shape used: `|| no_spec_impact.is_some()` in the condition plus `stored.no_spec_impact = entry.no_spec_impact.clone()`.

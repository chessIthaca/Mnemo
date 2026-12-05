+++
title = "a new plan-board entry field must be added to update_with_sections' persist condition"
created = "2026-12-03"
evidence = "src/app/plan_board.rs update_with_sections persist block; the no_spec_impact field hit this and was fixed with a test that reloads the board."
+++

`PlanBoard::update_with_sections` (src/app/plan_board.rs) writes the changed `BoardEntry` back to board.json only inside its persist block, which runs when deltas, sections or a no-spec-impact declaration changed, and copies only the named fields onto `stored`. A new entry field set in that function must be added to both the condition and the copy onto `stored`. Otherwise the call is accepted (the gate sees the in-memory value), but `board.get(id)` and the next session lose it.

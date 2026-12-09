## Decisions

- 2026-12-09: no spec impact: The behaviour changes are specified in the plan's external-lead and plan-board deltas. check_run.rs and merge.rs only implement plan-board's rule that the last merge starts the lead check. The merge notice keeps merge-gate's order: the new line sits before the Review line, so check-runs and merge-gate rules are unchanged. dispatch.rs only formats external-lead's stale-base line, with no routing, tier or brief change. src/app/plan_board.rs is named only as a file not to touch, so worker-brief is untouched.
- 2026-12-09: added step 3 (Integration check) because steps 2 and 1 ran in parallel

## Interfaces

- 2026-12-09: `src-tauri/src/mnemo2/team/lead_tools.rs` is shared. Step 1 owns the stale-base call sites (~1250-1260, ~1405-1411) and `status_views` (~1615-1676). Step 2 edits only the team_run_checks description string (~177). Neither edits the other's region.
- 2026-12-09: `mnemo2/plugin/skills/mnemo-lead/SKILL.md` is shared. Step 1 owns the "Fresh bases and other branches" section's two paragraphs (~149-151). Step 2 owns the Integration check paragraph that begins "Parallel steps need disjoint files" (~130). `mnemo2/plugin/skills/mnemo-review/SKILL.md`: step 1 owns the `stale_base` bullet (~15), step 2 the "After parallel steps" bullet (~76).
- 2026-12-09: File ownership: a step's "Don't touch" list names files that step must NOT edit; it does not claim them. Step 1 edits only dispatch.rs, its regions of lead_tools.rs (the stale call sites and status_views), agent_tier_tests.rs, and its paragraphs of the two SKILL.md files. Step 2 edits only check_run.rs, merge.rs, workflow_policy.rs, the team_run_checks description in lead_tools.rs, and its paragraphs of the two SKILL.md files. Neither step edits .coding/checks.toml, which both only run.

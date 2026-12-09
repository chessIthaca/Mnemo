+++
title = "the board's plan_create recall rider shows at most 3 uncited DECISION/HOW/BUG records"
created = "2026-12-07"
evidence = "plan_rider_* tests in steering.rs and plan_create_rides_only_the_typed_uncited_hits in board.rs"
sources = ["file:src/tool/steering.rs", "test:plan_rider_filters_types_before_the_broad_cap", "test:plan_create_rides_only_the_typed_uncited_hits", "file:.coding/analysis/2026-12-07-curated-memory-value.md"]
commit = "ce7d52509d5245b23e89b12a3b2009f379f6c257"
+++

The Mnemo2 board plan_create result appends a narrow RECALLED CONTEXT block built by plan_recall_block (src/tool/steering.rs): same fetch as the broad rider (8 candidates, 14-day age gate, title-term boost, bug pass for bug plans exempt from the age gate), but only DECISION:/HOW:/BUG: records survive, the type filter runs BEFORE the 3-slot broad cap, and a hit is dropped when the plan's context or steps already name its id, its 8-char id prefix, its knowledge rel_path, or a plan id the record also names. Capped at 3. The in-app create_plan and spawn_agent riders still use the broad recalled_context_block. Why: the 2026-12-07 measurement found the broad rider changed a decision in 1 of 20 recalls and spent 48% of its lines on PLAN records; the lead's own memory_search before planning is the recall that works.

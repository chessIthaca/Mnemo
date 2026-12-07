+++
title = "the lead's own memory_search before planning earns its cost; plan_create's automatic recall mostly does not"
created = "2026-12-07"
evidence = ".coding/analysis/2026-12-07-curated-memory-value.md (the judged table of 40 events) and .coding/analysis/2026-12-07-curated-memory-value-data.json"
+++

A measured result (2026-12-07; the report is .coding/analysis/2026-12-07-curated-memory-value.md, the script scripts/memory_value.py). Over 399 recall events in Mnemo and FactoryGame lead sessions, a judged sample of 40 found:
- 12.5% of recalls changed a lead decision.
- Explicit memory_search changed one in 20% of cases (30% counting record upkeep), with none misleading.
- plan_create's RECALLED CONTEXT block changed one in 5% (1 misleading, a stale BUG fix). It arrives after the plan is written, and about half its hits are PLAN records.

What changed decisions: board plans and OpenSpec requirements (indexed without any lead write) and a few DECISION/SPEC records. No HOW or BUG hit changed a sampled decision.

Decision: keep the mandatory explicit memory_search before plan_create; trim the automatic recall (top 3 DECISION/HOW/BUG, no PLAN records); narrow the write nudge rather than drop it; re-measure in about 4 weeks. These are open backlog items.

Caveats:
- With 20 cases per group, each figure has a margin of about ±18 points.
- Only about 4 weeks of lead transcripts survive, so cross-session re-reads of written records (3 of 232) and the never-recalled share (63%) are bounds.
- The mechanical "used" proxy is weak (precision about 25%): it should use a 50-message window and count plan ids as citations.

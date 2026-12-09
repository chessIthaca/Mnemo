## Decisions

- 2026-12-07: spec drift d3 waived: These are different subjects. The existing sentence is about body citations of missing paths: a path git answered has no rename for is `gone`. The new rule is about sources, and is only that a git failure is never reported as gone. The resolver already ends its lookups on a git failure rather than marking paths gone, so both hold.
- 2026-12-07: spec drift d4 waived: The stamps land on the derived index row's data, as moved_paths always has. The authored knowledge file (the record) is never edited, so the no-edit rule still holds. "Stamp on the record" in the new requirement means the derived row.
- 2026-12-07: spec drift d1 waived: This is resolved by the plan's modified delta for "A hit says how far it can be trusted", which adds both labels to the ordered set. The quoted opening words are deliberately unchanged, so the excerpt check still finds them.
- 2026-12-07: spec drift d2 waived: This is resolved by the same modified delta: its Why now covers gone sources and code changed since writing. The quoted opening sentence is unchanged.

## Interfaces

- 2026-12-07: Step 1 owns KnowledgeRecord.sources/commit and validate_sources in src/memory/knowledge.rs and the tool args in src/tool/memory/mod.rs; step 2 reads those fields and owns health.rs and retrieval.rs. Step 2 is dispatched after step 1 merges.

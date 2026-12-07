+++
title = "the tool-array budget test measures ~400 chars more in a workspace-unified build"
created = "2026-12-07"
evidence = "Measured 2026-12-07 on one tree: Planning prints 18_995 chars in `cargo test -p mnemo --lib` and 19_395 in `cargo test --workspace --lib`; the untrimmed first run of the workspace battery failed all six filters after three `sources` schema properties were added."
+++

`agent::factory::tests::every_tool_filter_stays_under_its_ceiling` (src/agent/factory.rs) runs each ToolFilter's advertised tool list through `tools_array_chars` and fails over a per-filter ceiling.

The number depends on the BUILD. A standalone run (`cargo test -p mnemo --lib <filter>`) counts one fewer tool than the workspace-unified build (`cargo test --workspace`, which is what run_checks and CI execute): feature unification turns on the deferred-group `load_tools` index line, ~+400 chars in EVERY filter (Planning 18_995 standalone vs 19_395 workspace-unified, measured 2026-12-07).

Consequence: ceilings are normally pinned within ~50 chars of the measured value, so adding one schema property to a memory/knowledge tool breaks the test even when the standalone numbers look comfortable — the memory_write + memory_update + memory_supersede `sources` properties cost 545 chars of schema in one step.

Procedure when a schema change trips it: measure with `cargo test --workspace --lib agent::factory::tests::every_tool_filter_stays_under_its_ceiling -- --nocapture`, then set `ceiling = measured + headroom` and record the figure and its cause in the test's long doc comment — the established deliberate-raise pattern; do not trim another tool's prose to hide the growth.

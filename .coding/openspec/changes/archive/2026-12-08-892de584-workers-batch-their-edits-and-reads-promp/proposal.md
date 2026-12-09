Workers make fewer, larger tool calls: several edits to one file go in one file_edit `ops` call, edits across files in one multi_edit, and several reads in one read_files call. A worker that edits the same file in back-to-back single edits is told so in the edit's result.

Why: a FactoryGame ergo worker (bgMusic01) made 172 requests in 28 minutes, each ending in exactly one tool call (median response 168 tokens), changing about 3 lines per round trip while re-sending about 96k tokens of context each time. A fully traced earlier ergo run (230 responses) showed:
- 206 responses with a single tool call;
- 76 small file_edit calls (100-300 characters), 47 of them directly after a file_edit on the SAME file;
- only 3 multi_edit calls;
- 98 read_files calls, mostly one small window each;
- 15 re-reads of a file it had just edited.
The edits were almost always correct; the cost is round trips and latency. Our tools already batch: read_files takes up to 10 entries, file_edit takes an ordered `ops` list (one write, all-or-nothing; SPEC tool-suite "A batched edit is all-or-nothing"), and multi_edit applies ops across files atomically. But the worker prompt never says to batch, and multi_edit's description ends "Use file_edit for a single file", which reads as discouraging batching.

Decisions:
- D1: the guidance goes in the kernel FILE_TOOL_RULES block (src/agent/prompt.rs, const FILE_TOOL_RULES around line 563), which every worker head carries. It's a short BATCH paragraph; keep it lean, since the head is cached but costs tokens.
- D2: the live nudge rides file_edit's own success result (the steering-layer pattern: advice at the moment of tool choice, not in the prompt). It's advisory only and never blocks or changes an edit.
- D3: the nudge state is per FileEditTool instance (each worker or session builds its own tool registry with its own sandbox). It holds the path and the count of the current streak of SINGLE-edit file_edit calls. A call in ops mode resets the streak, since it's already batched. Calls to other tools don't break the streak: the trace shows edit, read, edit on the same file is the common shape.
- D4: the nudge fires on the 2nd consecutive single edit to the same file and then not again until the streak breaks (a different path, or an ops-mode call), so it can't become noise.
- D5: the existing large-payload advisory (EMISSION_FRAGILITY_PAYLOAD_BYTES = 700, measured per op in ops mode) stays as it is. Batching is many small ops in one call, not one big payload, so the two advisories agree.

Verify:
- `cargo test -p mnemo --lib agent::prompt`
- `cargo test -p mnemo --lib tool::agent::file_edit`
- `cargo test -p mnemo --lib tool::agent::multi_edit`
- run_checks

The lead then measures a short ergo task's tool-call counts before and after (step 3).

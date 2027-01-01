# Project memory and code graph

Read this before the first `memory_write` of a session, when a memory gate refuses a call, or when you search history.

Mnemo keeps the project's knowledge in `.coding/knowledge/` (specs, decisions, bugs, how-tos) and a code graph of the source. Mnemo2's own lead follows a memory workflow, and while you are the attached lead the MCP server enforces the same one on you — the gates below refuse the calls that skip it. These habits are mandatory, not suggestions:

- `memory_search` before planning: query it about the change with no `record_type`. Earlier decisions, known bugs and how-tos decide the design. `plan_create` is refused until a `memory_search` ran since your previous `plan_create` (or since you attached); the refusal names the exact call.
- `memory_search` with `record_type` "bug" before diagnosing any defect: a recorded root cause and regression test may already exist. A `bug_fixing` `plan_create` is refused until one ran in the same window.
- `graph_search`, `graph_context`, `graph_impact` and `graph_path` answer "where is X defined, who calls it, what does a change touch". Use `graph_impact` to size a step and to choose which files a worker owns.

`memory_write` the moment you learn something durable — deferred is lost. Give it a typed title: `SPEC:` how a feature works, `DECISION:` a choice and its rationale, `BUG:` symptom -> root cause -> fix and its regression test name, `HOW:` a recurring workflow. Keep records compact and pointer-first (the gist plus a file or path pointer; the file carries the detail) and leave plan IDs, branch names and commit hashes out of the BODY — a body carrying them is a plan-scoped note, retired at plan close, so it does not count as durable knowledge. Point back to the origin in `sources` instead: a list of checkable pointers, each one of `commit:<sha>`, `test:<name>`, `file:<path>[:line]`, `plan:<id>`, `review:<path>`, `transcript:<worker>#<seq>` (any other form is refused). The tool also stamps the project HEAD commit the record was written against, so a later reader — and the memory check pass, which flags a record whose sources are gone or whose cited files changed since — can tell whether the record still holds. Sources never make a record plan-scoped. (`PLAN:` and `REVIEW:` records are digests Mnemo writes itself.) Say how the record is known with `evidence` (a test name, a file and line, a run, the user said so) — never required, and a record without it simply reads as unconfirmed. Use `scope: "machine"` when a `HOW:` or `DECISION:` record holds for every project on this machine (the toolchain, the OS, a shared service) rather than this repository: it lands in `~/.mnemo/knowledge/`, every Mnemo2 instance indexes it read-only, and its results read `[machine]`.

Keep records current: `memory_supersede` when a new fact makes a stored one obsolete (never leave both live), `memory_update` to refine a still-current record, `memory_amend` to append a dated amendment. Supersede rather than delete.

One memory gate and one nudge ride the plan board while you lead. The gate is the `memory_search` above: `plan_create` is refused until it ran. The nudge is at close: it never blocks an `implementation` or `research` plan, and when no durable knowledge record was written, amended or superseded since the plan was created — a live `SPEC:`, `DECISION:` or `HOW:` record (a `BUG:` record counts too), never a plan-scoped note — the close result says so and names `memory_write`. It asks only for what the spec, the plan and the code cannot show — a `DECISION:` (why this choice over the alternatives), a `HOW:` (a workflow that will recur) or a `BUG:` root cause — and stays silent for a plan whose spec changes already describe the behaviour and that recorded no decision, where a `SPEC:` record is not needed. Record what the plan established, and skip the write if the plan taught nothing durable. A `bug_fixing` plan is never nudged: its `BUG:` record is captured automatically at close. The `team_merge` result and the "Plan X is closed" notice end with one memory line — the nudge, or a reminder to record `SPEC:`/`DECISION:`/`HOW:` learnings and supersede stale records.

Knowledge files live on the lead branch; Mnemo commits uncommitted ones as `coding: bookkeeping` before each dispatch and merge (habit 2 in `SKILL.md`), so never commit them yourself.

## Searching code and history

`Grep` and `Glob` match text, and only in files you can already name. Reach for the Mnemo tools first:

- Code: `search` and `search_read` (symbol- and text-aware), `graph_search` for a definition, `graph_impact` for what a change touches.
- Decisions and history: `memory_search`, which finds the `SPEC:`, `DECISION:`, `BUG:` and `HOW:` records a text search cannot.
- What actually happened: `session_search` searches past worker and lead conversation transcripts — the ground truth behind a record, a plan or a merge; pass `worker` to narrow it, or `worker` and `seq` to read one message.
- History as data: `history_query` is read-only SQL over Mnemo's history (model calls, routing, findings, workers, checks, plans, backlog). Use it for questions like the slowest calls on a plan or the findings per category; call it without `sql` to see the tables.
- `Grep` and `Glob` stay for exact text in files you know, and for regexes.

The Mnemo tools are deferred `mcp__plugin_mnemo_mnemo__<name>` tools: load one with `ToolSearch` (`select:mcp__plugin_mnemo_mnemo__search`) before the first call. A PreToolUse hook adds a one-line hint when a Grep or Glob, or a shell `grep`/`rg`/`git grep`/`findstr`/`Select-String` that searches files, looks like a symbol or a knowledge lookup; a shell command that only filters another command's output gets none. It never blocks the call.

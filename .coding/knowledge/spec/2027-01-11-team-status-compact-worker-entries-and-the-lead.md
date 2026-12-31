+++
title = "team_status answers short, names the parts left out, and carries the lead object"
created = "2027-01-11"
evidence = "tests team_status_names_the_parts_it_left_out, team_status_include_returns_each_part_like_detail, a_plain_status_view_leaves_the_conversation_out"
sources = ["file:src-tauri/src/mnemo2/team/lead_tools.rs", "file:src-tauri/src/mnemo2/team/check_activity.rs", "test:team_status_names_the_parts_it_left_out", "commit:0c4466eb"]
+++

Mnemo2's `team_status` tool (`src-tauri/src/mnemo2/team/lead_tools.rs`) answers `{"action":"team_status","result":[...],"lead":{...},"check_activity":{...},"more":[...]}`, plus `spec_hygiene` when a count is not zero.

- Default entry (`short_entry`): what the lead acts on. Null fields are left out, `name` only when it differs from the id, no `routing`, the review summary cut to 160 characters, the agent cut to seven fields, at most five `stale_overlap` names plus `stale_overlap_more`, and `review_risk` only when it is high. Open findings and checks stay, also as empty lists. A merged worker keeps only id, kind, status, model, plan_id, plan_step, merge and error.
- `more` names the parts left out, in the order of `STATUS_PARTS`; `include` with those names returns each part exactly as `detail` does. `opening_prompt` and `brief` can be included too, but `more` never names them, because every worker has them.
- `check_activity` is short too (`CheckActivity::brief`): the queue, counts for the run on the machine now, and at most three recent runs that concern the asked worker or plan, failed commands whole, flaky tests only as a count. `include: ["check_runs"]` returns the full last five runs of the machine.
- `detail: true` returns the whole WorkerRecord without the conversation, and without `opening_prompt` and `brief` unless included. An unknown worker_id is an error result.
- `lead`: {"kind":"external"|"in_app","attached","since_ms","idle_since_ms"}, read under one external-state lock. A tools/call attaches the external lead before the tool runs, so an MCP caller always sees attached=true.
- `ToolResult.data` did not change: the compact entry of `worker_status_view`, or the whole record on `detail`. Internal readers use it, so shorten only the text.
- A plain call must not convert the workers' conversations to JSON (`status_record_view` empties them first): they are megabytes per call and nothing reads them there.

Why parts and not a shorter fixed answer: most of the old text was check runs of other workers and names of flaky tests, which a lead rarely needs, but when it does, it needs them whole.

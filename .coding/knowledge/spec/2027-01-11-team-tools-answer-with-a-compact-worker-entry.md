+++
title = "team tools answer with a compact worker entry"
created = "2027-01-11"
evidence = "tests a_review_answer_does_not_repeat_the_whole_summary, team_tools_answer_with_the_compact_worker_entry"
sources = ["file:src-tauri/src/mnemo2/team/lead_tools.rs", "test:a_review_answer_does_not_repeat_the_whole_summary", "commit:0c4466eb"]
+++

Every Mnemo2 team tool that changes one worker answers with the same short worker entry as `team_status` (`worker_answer` and `short_entry` in `src-tauri/src/mnemo2/team/lead_tools.rs`), without `more`. `ToolResult.data` keeps the full record for internal callers.

Two groups keep the longer compact entry of `worker_status_view`, where `routing` and null fields still show: the `team_dispatch` answer, and the answers that carry a `claude_agent`, `claude_session` or `continue_agent` block, because the lead acts on that block at once.

Briefs, opening prompts, inboxes, check output, finding detail and review evidence are never in these answers; ask `team_status` for them with `include`. Why: full records were about 6 KB per call and filled the lead's context.

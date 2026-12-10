+++
title = "keep the spec drift check, but run the write-time preview off the lead's path"
created = "2026-12-10"
evidence = "history_query over findings/plans/llm_requests on 2026-12-10; user agreed to the recommendation (\"Yes, plan it\")."
sources = ["file:src/app/openspec/drift.rs", "file:src/app/plan_board.rs", "file:src/app/tool/workflow/board.rs"]
commit = "8120d05e5555a5059de9e08d8be536f2f4cb9466"
+++

Decided 2026-12-10, after the FactoryGame lead reported that one plan cost three spec drift preview waits and the last one ran out of time.

Measured on Mnemo's own board:
- Of 55 plans with spec deltas, 10 had close-time drift findings: 28 findings, 8 fixed (in 6 plans, about 1 plan in 9), 20 waived.
- 2 of the waivers quoted Mnemo's own "- Superseded during plan …" Decisions lines.
- The drift calls ran on the trivial tier (deepseek-flash, effort low). They averaged ~36 s (max 129 s); on Ollama deepseek-v4.1-flash, ~65 s (max 202 s).
- Prompts were ~12k tokens on average (the whole BEFORE and AFTER spec), and nearly all of the ~3-8k completion tokens were reasoning for an answer that is usually [].

Choice:
- Keep the close-time drift gate. It catches real stale prose at the cheapest moment.
- Make the write-time preview cheap for the lead. With a lead notice channel it runs in the background and its findings arrive as one notice ("Spec drift preview for plan …").
- The model reads only current text: no History lists, no Removed Requirements, no Superseded lines. It gets the changed blocks instead of the whole earlier spec.
- Specs over 12,000 characters are checked in parallel parts split at headings, so one pass covers the whole spec.

Rejected:
- Dropping the preview: it is where a contradiction is cheapest to fix.
- Caching the preview: each update changes the deltas it checks.

Open follow-up: the reasoning effort. Even "low" spends thousands of reasoning tokens per call. Compare the spec_drift trace rows (history_query llm_requests, purpose spec_drift) before trying a no-reasoning effort for drift calls.

+++
title = "avoid and retry plan_create refusals cheaply (spec_owners first, then draft_id retries)"
created = "2026-12-06"
evidence = "Live run after rebuild on 2026-12-06; tests a_refused_plan_is_held_and_resumed_by_draft_id, a_plan_create_without_recall_is_held_and_the_search_is_run, spec_owners_agrees_with_the_spec_impact_gate"
+++

Before writing a plan: run spec_owners on every file the steps will name. Shared anchor files have two owners, for example src-tauri/src/mnemo2/mcp_server.rs = external-lead + tool-suite and src/app/plan_board.rs = plan-board + worker-brief. Add a spec_deltas entry per owner, or spec_impact {none, reason} for owners whose behaviour doesn't change. Make sure every step names a file path, and (as the external lead) run memory_search first. When plan_create still refuses, it holds the plan as a draft under .coding/tmp/plan-drafts/ and names the draft id. Retry with {draft_id} plus only the fields to change: step_edits [{step, text}] for single steps, spec_impact or spec_deltas for the impact gate. Never resend the whole plan. A missed memory_search is run by Mnemo itself, so that retry is the draft_id alone. One refusal lists every gate's issues, so fix them all in one retry. Verified live 2026-12-06: the recall hold was retried with draft_id only, and a thin + governed plan was retried with step_edits + spec_impact.

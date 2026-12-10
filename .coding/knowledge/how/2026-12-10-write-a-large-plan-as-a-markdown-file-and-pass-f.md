+++
title = "write a large plan as a Markdown file and pass from_file to plan_create/plan_update"
created = "2026-12-10"
evidence = "tests a_plan_file_supplies_the_prose_fields, a_refused_file_plan_is_held_expanded, plan_create_from_a_file_passes_the_mcp_layer, added_revision_of_a_plan_added_requirement_supersedes_it"
sources = ["file:src/app/plan_drafts.rs", "file:src/app/tool/workflow/board.rs", "file:src/app/plan_board.rs"]
commit = "fe3675a0e50c2d415ab7fdebd01d77c6e3167465"
+++

plan_create and plan_update accept `from_file`: a project-relative path to a `.md` file under .coding/tmp/plan-drafts/. Write the file with a file tool, so it needs no JSON escaping. A plan of ~20 KB with quotes, backticks and code broke twice as one inline JSON call.

Format:
- the first `# <title>` line;
- then `## Goal`, `## Context`, `## Steps`, `## Interfaces`, `## Acceptance scenarios`. Only these exact headings switch sections; other `#`/`##`/`###` lines and fenced code stay in their section verbatim;
- under Steps, each `### <header>` starts a step, which becomes `**header** body`;
- Interfaces and Acceptance are top-level `- ` bullets.

Behaviour:
- Fields sent in the JSON call win over the file. spec_deltas, spec_edits, spec_impact, kind and bug stay JSON.
- For plan_update, the file maps to context_append, add_steps, add_acceptance_scenarios and interface; a title or Goal is refused.
- A refused create holds the EXPANDED fields as its draft, so a draft_id retry does not need the file.
- The file is never changed.
- Code: src/app/plan_drafts.rs resolve_plan_file; it is also expanded in mcp_server.rs call_tool before the recall gate.

Also: plan_update can revise a requirement the same plan added by sending it under `added` or `modified` with revised_because. Both fold into one revision (PlanBoard::fold_plan_revisions).

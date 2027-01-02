## Decisions

- 2027-01-01: no spec impact: Only for agent-workers: claude_code.rs ships more files of the same plugin and serve.rs adds titles to the two project tools; how agents and the bridge work does not change. The changed behaviour is in the deltas for plan-board, tool-suite and external-lead.
- 2027-01-01: added step 5 (Integration check) because steps 1 and 2 ran in parallel

## Interfaces

- 2027-01-01: src-tauri/src/mnemo2/mcp_server.rs: the titles step owns tool_list, TOOL_FACTS, tool_annotations and the tests about them; the guide step owns only the plan_show line in LEAD_INSTRUCTIONS and the test plugin_skills_and_instructions_name_only_listed_tools. Neither reformats the rest of the file.
- 2027-01-01: plan_show's parameters and answer are exactly as the plan_show step says: include (array of section names), step (1-based number), full; the last line of a short answer starts with "More: ". The guide step describes that and does not wait for it.
- 2027-01-01: mnemo2/plugin/README.md belongs to the privacy step; the skills belong to the guide step.

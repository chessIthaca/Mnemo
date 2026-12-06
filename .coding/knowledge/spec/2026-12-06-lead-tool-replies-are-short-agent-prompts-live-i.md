+++
title = "Lead tool replies are short: agent prompts live in a file, status detail and plan_show trimmed"
created = "2026-12-06"
evidence = "agent_tier_tests.rs claude_agent_prompt_is_a_short_pointer_to_the_prompt_file; board.rs plan_show_abbreviates_done_steps_unless_full"
+++

claude_agent blocks from team_dispatch, team_audit_dispatch, agent resume and relocation write the full agent prompt (without the launch-token line) to <project root>/.coding/tmp/agent-prompts/<worker_id>.md (git-ignored, overwritten each time) and carry a pointer prompt of at most 1,200 chars: launch-token line, worker id, checkout path and "on branch <branch>" (the launch sweep matches it), core rules, and "Read <abs path> with the Read tool before anything else". A failed write keeps the full prompt in the block. team_audit_dispatch replies stay under 4 kB. team_status detail=true omits opening_prompt and brief unless include ["opening_prompt"|"brief"] asks. plan_show shows done steps as their header line unless full: true. Remote claude_session prompts are unchanged (a host cannot read the local file). Code: src-tauri/src/mnemo2/team/dispatch.rs (point_block_at_prompt_file, agent_pointer_prompt), lead_tools.rs, control.rs; src/app/tool/workflow/board.rs (abbreviate_done_steps).

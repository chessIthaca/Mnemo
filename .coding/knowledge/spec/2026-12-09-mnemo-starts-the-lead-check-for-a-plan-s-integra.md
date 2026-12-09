+++
title = "Mnemo starts the lead check for a plan's Integration check step, and the stale-base line only shows on file overlap"
created = "2026-12-09"
evidence = "check_run.rs real-git tests the_last_merge_starts_the_lead_check_that_ticks_the_integration_step, a_running_lead_check_defers_the_integration_check, a_merge_that_leaves_another_step_starts_no_lead_check, no_checks_leave_the_integration_step_to_the_lead; agent_tier_tests a_stale_base_without_overlap_adds_no_line_and_no_hint. Live: the merge of the last regular step of a parallel plan reported \"only the Integration check step is left, so Mnemo started the lead check\" with no lead call."
sources = ["file:src-tauri/src/mnemo2/team/check_run.rs", "file:src-tauri/src/mnemo2/team/merge.rs", "file:src-tauri/src/mnemo2/team/dispatch.rs", "test:the_last_merge_starts_the_lead_check_that_ticks_the_integration_step", "test:a_stale_base_without_overlap_adds_no_line_and_no_hint"]
commit = "18835b82d30334b556d92f420a501daf31b9e55f"
+++

Two lead-facing behaviours of the Mnemo2 team runtime (src-tauri/src/mnemo2/team):

1. Integration check step, start to finish.
   - When steps run in parallel, the plan board appends an "Integration check" step (`PlanBoard::ensure_integration_step`).
   - The merge whose step tick leaves that step as the plan's only undone step starts the lead check itself: `after_merge` (merge.rs) → `TeamRuntime::start_integration_check` (check_run.rs). The merge notice says "Plan X: only the Integration check step is left, so Mnemo started the lead check." before its Review line.
   - A pass on a tip containing every recorded merge of the plan ticks the step and tries to close the plan (`tick_integration_steps`).
   - When a lead check is already running, the merge notice says another follows. `CheckRuns::lead_check_pending` is set, and the running check's tail (`run_lead`, after its own tick and notice) starts one more through `start_pending_integration_check`, sending an `integration-check:` notice. That is at most one extra run, and a plan the running check covered is never checked twice.
   - When no checks are configured, or Git fails, the merge notice says the check could not start. The lead then runs team_run_checks, or verifies the combined result and calls plan_step_done.
   - The automatic check runs worker- and lead-scope commands, never on_request ones. In this repo that is about 8.5 minutes.

2. Stale base.
   - `stale_base_line` (dispatch.rs) returns `None` when Git compared the branches and none of the missing lead commits' files are files the worker changes.
   - team_check and team_merge add a "stale base:" line only on overlap (it names the files) or when Git could not compare (plain count).
   - team_status always shows the `stale_base` count, plus `stale_overlap` when non-empty. Its `hint` (the team_integrate call) appears only where a line is due.
   - Mnemo's own bookkeeping commits never count.
   - Two parallel steps that edit different regions of the same file still count as overlap, and the line names the file.

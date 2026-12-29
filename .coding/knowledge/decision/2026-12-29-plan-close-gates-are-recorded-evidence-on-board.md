+++
title = "Plan close gates are recorded evidence on board rows, compared by merge set"
created = "2026-12-29"
evidence = "plan_board tests a_lead_check_without_the_latest_merge_is_stale and research_docs_only_and_unmerged_plans_skip_both_gates; ledger test close_evidence_without_a_repo_is_only_the_merges"
sources = ["file:src/app/plan_board.rs", "file:src-tauri/src/mnemo2/ledger.rs", "file:src-tauri/src/mnemo2/team/check_run.rs", "plan:46d0c91a", "test:a_lead_check_pass_closes_a_one_step_plan"]
commit = "7898f7b038abb836fd26f921903e73baef0120b4"
+++

The lead check (G9) and the closing verification (G10) gate `PlanBoard::try_close` as evidence stored on the plan's board.json row, not as an extra plan step.
- `lead_check` is set by a passing `run_lead`. `closing_verification` is set by `plan_step_done closing_verification`.
- Each record keeps a snapshot of the plan's merge commits. It counts only while that set equals the plan's current merges, so any later merge or revert makes it stale. Comparison is by set, not order.

Rejected alternatives:
- Appending an Integration check step to every plan: a step can be ticked by hand, and it collides with the lead's own final steps.
- A docs-only flag on MergeRecord: it would need a migration. Instead, docs-only is computed at close from git (`docs_only_change` against each merge's first parent).

Seam rules:
- `TeamLedger::close_evidence` defaults to empty evidence. Empty merges exempt both gates, so a ledger that does not implement it fails open.
- In Mnemo2 every production `RecordsLedger` must be built with `with_repo(git, root)`. Without a repo, `lead_check_configured` is false, which silently exempts G9.
- A plan whose last step the lead ticks itself gets no automatic lead check. Run `team_run_checks` with no worker_id.

Pointers: src/app/plan_board.rs (`close_gates`, `lead_check_exemption`), src-tauri/src/mnemo2/ledger.rs (`close_evidence_for`), src-tauri/src/mnemo2/team/check_run.rs (`run_lead`).

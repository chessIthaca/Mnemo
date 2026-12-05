+++
title = "openspec governed-files coverage of the mnemo2/team module children"
supersedes = "2026-11-08-openspec-governed-files-coverage-of-the-mnemo2-t"
created = "2026-12-03"
evidence = ".coding/openspec/config.yaml at merge 94195deb; cargo test --test integration openspec passed"
+++

Since plan a7fd9b84 (merge 94195deb, 2026-12-03) each src-tauri/src/mnemo2/team file is governed by exactly one capability in .coding/openspec/config.yaml. dispatch-routing: team/routing.rs, dispatch.rs, escalation.rs, nudge.rs plus tests routing/fix_round/nudge/agent_tier. external-lead: team.rs, external_lead.rs, lead_tools.rs, audit.rs, integrate.rs plus tests agent_dispatch/audit_agent/finish; its anchor is mcp_server.rs, shared with tool-suite. tier-ladder: team/persistence.rs, which converts retired tier ids. worker-brief: spawn.rs, guardrails.rs, pump.rs, control.rs; its anchor is src/app/plan_board.rs, shared with plan-board. record.rs belongs to worker-lifecycle, deletion.rs to worker-lifecycle, review.rs to review-findings and merge.rs to merge-gate. The ledger, deletion, pool, agent_watch and check_run test files and the hub team/tests.rs are left ungoverned on purpose. The team/tests/*_tests.rs glob was removed. Globs are supported (tests/integration/openspec.rs is_glob/glob_matches).

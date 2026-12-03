+++
title = "External model swaps vs Laya's routed pin (obsolete: per-turn routing removed)"
supersedes = "2026-11-03-external-model-swaps-must-clear-only-laya-s-rout"
created = "2026-12-03"
evidence = "The per-turn routing removal: no RouteOnce/RouteSessionState in src/agent; reroute rows in src-tauri/src/mnemo2/team."
+++

Obsolete. The agent loop no longer has a per-turn router or a routed pin, so set_explicit_provider only sets the provider and records no reroute row. Dispatch-level reroutes (team_resume and escalation) still write reroute label rows to dispatch_routing.jsonl. See "DECISION: Pre-prompt per-turn model routing is removed with Laya".

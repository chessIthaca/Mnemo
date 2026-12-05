+++
title = "Laya is removed; the lead picks the tier and a kNN over past outcomes is only a hint"
supersedes = "2026-11-08-mnemo2-routes-in-auto-mode-mnemo1-keeps-enforce"
created = "2026-12-03"
evidence = "The user's decision; the measurements in the removal plan's context. Tests: auto_tier_uses_knn_when_it_clears, explicit_tier_never_overridden_by_knn, off_mode_still_logs_route_and_outcome, old_laya_and_routing_tables_are_ignored_and_dropped_on_save, endpoints_save_prunes_laya_hosted_key, cleanup_removes_laya_artifacts_keeps_dispatch_log."
+++

The user decided on 2026-12-02 to remove the Laya classifier from Mnemo entirely, after measuring 515 proven tiers:
- local Laya: 27.3% exact, said "medium" 99.4% of the time;
- hosted Jev: 40.8% exact, against 37.9% for always answering "routine";
- kNN over past outcomes: 65.5% exact on the 22% of steps it decides at share 0.80;
- the lead's own pick: 74.5% exact and 92.4% within one tier.

Now:
- An explicit tier always runs as given.
- `tier: "auto"` runs on the kNN vote over `~/.mnemo/laya/training/dispatch_routing.jsonl` (src/agent/route_knn.rs `RouteKnn`; src-tauri/src/mnemo2/dispatch_routing.rs `classify_dispatch`) when at least `knn_min_rows` (30) labelled steps exist and the top share is at least `knn_min_share` (0.80). Otherwise it runs on `fallback_tier`, or on high for review_risk high or a bug_fixing plan.
- When a cleared hint disagrees with the lead's tier and the mode is not off, the dispatch result adds one "Routing hint: past similar steps finished at X (share S); you chose Y." line. The hint never overrides.
- Every dispatch writes route, outcome and reroute rows in every routing mode.
- `[routing] mode` keeps off|shadow|suggest|auto:
  - off hides the hint and nudges;
  - auto also makes tier optional, auto-escalates, and resumes after usage limits.

Removed with Laya:
- laya-serve and its download;
- hosted Jev mode;
- the Laya settings and the Laya check;
- memory auto-typing, tool-choice steering and failure triage (with its kNN);
- kernel per-turn routing, reflex and step lanes;
- the drift nudge and the route-fix auto downshift;
- LayaConfig and RoutingConfig.

Kept:
- the `.coding/laya` learnings export and import;
- the `~/.mnemo/laya/training` paths;
- serde aliases for old rows (`laya_tier`, `routed_by: "laya"`);
- the `laya-hosted` reserved endpoint name.

On start, src-tauri/src/mnemo2/laya_cleanup.rs deletes the old download and retired training files. Old `[general.laya]` and `[general.routing]` tables are ignored and dropped on save, and a stale `laya-hosted` key is pruned from keys.toml on save.

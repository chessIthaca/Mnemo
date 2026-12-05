+++
title = "Mnemo2 team_dispatch runs the lead's tier; tier auto takes the kNN hint, else the fallback"
supersedes = "2026-11-03-mnemo2-team-dispatch-asks-laya-once-per-implemen"
created = "2026-12-03"
evidence = "Tests auto_tier_uses_knn_when_it_clears, auto_tier_falls_back_without_knn, explicit_tier_never_overridden_by_knn, hint_line_only_when_knn_disagrees, off_mode_still_logs_route_and_outcome."
+++

The modes off, shadow, suggest and auto stay in the global <config_dir>/mnemo2.toml [routing] table (default off).
- off hides the hint line and escalation nudges.
- shadow and suggest show the hint, and their nudges are advice.
- auto also makes tier optional, escalates failing workers by itself and resumes after usage limits.

Every implementation dispatch writes a Route row with its text, whatever the mode. An explicit tier runs as given; tier auto takes the cleared kNN vote, else fallback_tier (high for review_risk high or bug_fixing). When a cleared hint disagrees with the lead's explicit tier, the result shows "Routing hint: past similar steps finished at X (share S); you chose Y." (src-tauri/src/mnemo2/team/routing.rs route_implementation_dispatch, team/dispatch.rs dispatch_routing_line).

+++
title = "Mnemo2 explicit-choice dispatches run at once; the kNN hint is computed inline"
supersedes = "2026-11-05-mnemo2-explicit-choice-dispatches-defer-the-laya"
created = "2026-12-03"
evidence = "Tests explicit_tier_never_overridden_by_knn, hint_line_only_when_knn_disagrees, off_mode_still_logs_route_and_outcome in src-tauri/src/mnemo2/team/tests.rs."
+++

There is no background classification any more. route_implementation_dispatch (src-tauri/src/mnemo2/team/routing.rs) runs an explicit tier or model as given. It records routed_by "lead", or "lead_override" when a cleared kNN hint disagrees, and it writes a Route row (plus a LeadOverride row) in every mode. classify_dispatch (dispatch_routing.rs) consults only RouteKnn within its budget.

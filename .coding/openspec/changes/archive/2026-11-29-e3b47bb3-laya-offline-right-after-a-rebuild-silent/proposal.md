A dispatch while the model server is still starting waits briefly for Laya instead of falling back at once. When Laya really is offline, a high-risk dispatch runs on the high tier rather than the routine fallback, and the dispatch answer states the tier it fell back to.

ROOT CAUSE (src-tauri/src/mnemo2/team/routing.rs ~1062-1091):
- Auto routing calls classify_dispatch inside `tokio::time::timeout(Duration::from_secs(3), ...)`.
- `Ok(Ok(None)) | Err(_)` maps to skip "offline". A classifier with no answer yet (the model server is still loading after a restart) returns None, or the call times out.
- In RoutingMode::Auto, an offline result then takes `settings.fallback_tier`, which defaults to "routine" (dispatch_routing.rs:338). It ignores the dispatch's review_risk.
- The dispatch answer (team/dispatch.rs ~404-410) says only "Laya: offline.". The worker JSON shows routed_by "lead", lead_tier "routine", which reads as if the lead chose routine.

DECISIONS:
1. Startup grace. When the attempt yields offline (None or timeout), retry classify_dispatch with a short backoff (e.g. 1 s, 2 s, 4 s ...) for up to ROUTING_STARTUP_GRACE = 30 s in total, then give up as today. A decision that arrives within the grace window is used normally. Hold the routing_permit only per attempt, never across the sleeps.
2. Risk-aware fallback. When Laya is still offline after the grace window, in Auto mode, a dispatch with review_risk "high" resolves the "high" tier instead of settings.fallback_tier. Everything else keeps fallback_tier. An explicit tier or model from the lead always wins, unchanged.
3. Honest answer. The dispatch answer's Laya line for an offline fallback becomes "Laya: offline; ran on the <tier> tier (fallback)." The worker routing record keeps routed_by "fallback" (new value) instead of "lead" when the tier came from the offline fallback. Check every reader of routed_by (dispatch_routing.jsonl rows, the Laya/kNN training filters, Mission Control) and keep fallback rows out of any training data, the same way lead rows are treated today, or stricter.
4. Suggest mode stays as it is: it refuses with "Laya is not running; pass a tier", after the same grace window.

REGRESSION TEST: `an_offline_laya_at_startup_is_waited_for_before_the_fallback`. It goes in the routing tests of src-tauri/src/mnemo2/team (or wherever the existing Auto-routing dispatch tests live; use their StubClassifier-style fake). The fake classifier returns None for its first two calls and a cleared "hard" decision on the third. The test asserts that the dispatch is routed by Laya to the high tier.
- Today it fails: the first None maps straight to offline, and the worker runs on the routine fallback (routed_by "lead").
- Use tokio's paused time (`#[tokio::test(start_paused = true)]` or time::pause) so the backoff costs no wall time and the test stays within the 10 s budget.

CONSTRAINTS:
- Never git stash.
- Team code calls git only through the Git seam.
- Every runtime/team test stays within the 10 s budget (test_budget.rs).
- Use #[expect(..., reason)], not #[allow].
- Temp dirs go under target/.
- Run only targeted tests plus cargo clippy --workspace --all-targets.

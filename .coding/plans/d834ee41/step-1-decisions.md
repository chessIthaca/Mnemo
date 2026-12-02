## Decisions the plan left open
1. `tier: "auto"` is accepted and offered in every routing mode. A missing tier still means auto only in Auto mode. Elsewhere it keeps today's default-model path, so IPC dispatches and the `tier_is_optional_only_in_auto_mode` test are unchanged.
2. The high-stakes fallback stays: with no cleared hint, auto picks the high tier when review_risk is high or the plan is bug_fixing.
3. `classify_dispatch` returns `Some` for any kNN vote, with `cleared = share >= knn_min_share`. An under-gate vote is still logged as a near-miss.
4. Route-row `skip` is only None, "too_short" or "one_tier". "offline" is no longer written. The threshold is always `knn_min_share`.
5. The hint line drops the plan's "of N" because WorkerRouting does not store k. It reads `Routing hint: past similar steps finished at {hint} (share {s:.2}); you chose {tier}.` It appears only when routed_by is "lead_override" and the mode is not Off. A LeadOverride row is still logged in Off mode.
6. Auto dispatches always get an info line, in every mode: `Tier auto: ran on X (learned from past work, share S).` or `Tier auto: no clear routing hint; ran on the X tier (fallback).`
7. The logging gates go by the worker record (`routing.is_some()`), not by mode. Strike nudges get an extra `mode != Off` gate so Off stays free of notices.
8. The nudge notice text "Laya nudge:" becomes "Routing nudge:".
9. The team_dispatch tool timeout stays at 48_000 ms as a constant.
10. `production_lead_open_wires_the_live_classifier_slot` becomes `production_lead_open_loads_the_routing_settings`, keeping only the mode assert.
11. The ledger shows legacy routed_by values (such as "laya") as they are, with no remapping.
12. Test fixtures keep `routing_answer(label, conf)`. It now returns the hint tier, which keeps about 57 call sites unchanged; the seeded kNN gives share 1.00.

## Risks that contradict the plan
1. runtime/tests.rs has to change in step 1 (S2 and S4), although the plan gives it to step 3. Without that the test build breaks, because it uses `set_classifier_for_test`, `classifier_slot_for_test` and `laya_tier`.
2. S4 is far over the size budget: about 60 tests in the 30k-line team/tests.rs need edits, and a mechanical triple-to-pair change touches about 40 call sites. Splitting it would leave a broken build, and the 5-sub-step cap leaves no room. Dispatch S4 on high.
3. Narrowing: in Shadow, Suggest and Auto, today's gate also logged workers that have no routing record (legacy records and plan-free test dispatches). The record gate stops that. Some tests may change.
4. Off mode now writes route rows and records routing, so tests that assert "no log in off" change (for example 10707).
5. The chips don't know the routing mode. In Off mode the UI now shows "lead chose X" or "Hint: ..." chips, while the plan says Off hides the hint. Step 2 or a later step could pass the mode in.
6. The WorkerRow nudge chip goes away even though strike and review nudges remain, which is what the plan asks for.
7. Wire skew: between S2 and S5 the frontend reads `laya_tier` while the backend sends `hint_tier`, so the chips degrade for that window.
8. Two tests are deleted:
   - `read_back_answer_draws_no_drift_nudge` is the regression test recorded in `.coding/knowledge/bug/c8ca85c6.md`. The lead should supersede that record in step 6.
   - `team_dispatch_timeout_outlasts_the_laya_startup_grace` goes with the startup grace.
9. Text left for step 6: the plugin SKILL.md:200 still says "Laya nudge", and the doc comments at dispatch_routing.rs:637 and :664 mention a Laya nudge.
10. route_eval and summarize_rows will now see fallback route rows with skip None and no source. Step 3 owns that code.

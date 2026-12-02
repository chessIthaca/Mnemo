**S3 — Logging gates go by the worker record, not the routing mode (plan d834ee41 step 1, part 3 of 5)**

Tool rule: use Mnemo's search / search_read to find code, graph_context and graph_impact before deleting or renaming any symbol (fix every caller in this sub-step), and memory_search for earlier decisions. Fall back to grep only for exact-string checks.

Intent: Route, outcome, reroute and nudge rows are written for any worker that carries a routing record, whatever `RoutingMode` is. Once S4 lands, every implementation dispatch carries one, so Off mode keeps feeding the kNN log. The gates stop taking a mode.

Tools: use Mnemo's tools before Grep, Glob or Bash grep. Run `graph_context` on `logs_routing`, `logs_label` and `claim_nudge` to list every caller, and use `memory_search` for earlier decisions. Fall back to Grep only for exact-string checks. Line numbers are from the base commit.

Files and edits:
1. team/routing.rs, about lines 309-328. Replace both functions and their docs:
   ```rust
   /// Whether the routing rows (`nudge`, `nudge_ignored`) are written for this
   /// worker: it carries a dispatch routing record. The mode never matters:
   /// the kNN hint learns from every routed dispatch (plan d834ee41).
   pub(super) fn logs_routing(record: &WorkerRecord) -> bool {
       record.routing.is_some()
   }

   /// Whether a label row (an `outcome`, or a hand's reroute) is written:
   /// a routed worker, or one a hand rerouted at least once.
   pub(super) fn logs_label(record: &WorkerRecord) -> bool {
       logs_routing(record) || !record.reroutes.is_empty()
   }
   ```
   `routing_mode()` stays; it is still used near line 788.
2. control.rs about 559 and 564: `logs_label(&record, self.routing_mode())` becomes `logs_label(&record)`, and the same for `logs_routing`. Change the comment at 556-558 to "Label rows and nudge rows follow the record."
3. merge.rs about 631 and 636: the same change, and update the comment at 625-630.
4. spawn.rs about 869: `logs_label(&record)`.
5. pump.rs:
   - Near 1676-1682, delete the `let mode = routing.read()...mode;` read and use `.filter(|_| logs_label(worker))`.
   - Strike nudge, near 1861: `if settings.nudges {` becomes `if settings.nudges && settings.mode != RoutingMode::Off {`. Off-mode records carry routing after S4, and this keeps Off free of nudge notices as before.
   - `RoutingMode` stays imported (it is used at 1841).
6. deletion.rs about 835 and 837: `logs_label(worker)` and `logs_routing(worker)`. Remove `use crate::mnemo2::dispatch_routing::RoutingMode;` at line 21. Update the comment at 828-833 ("the record decides").
7. nudge.rs:
   - `claim_nudge(records, worker_id, enabled)` drops the `mode` parameter.
   - Remove `let logs = logs_routing(worker, mode);` and the `ClaimedNudge.logs` field and its doc. A claim already requires `worker.routing`, so the row is always written.
   - In `deliver_nudge`, remove the `if claim.logs {` wrapper and always append the `Nudge` row. Update its doc ("behind the same logs_routing gate" becomes "always, a claimed nudge is a routed worker").
   - `try_strike_nudge` calls `claim_nudge(nudges.records, worker_id, enabled)`.
   - Drop the `logs_routing` import if it becomes unused. `RoutingMode` probably becomes unused in nudge.rs too; remove it if the compiler says so.
8. review.rs near 398: `claim_nudge(&self.records, worker_id, enabled)`. The existing `settings.mode != RoutingMode::Off && settings.nudges` gate at 394 stays.
9. team/tests.rs:
   - Rename `off_mode_unrerouted_merge_writes_no_outcome_row` (about 10763) to `legacy_unrouted_merge_writes_no_outcome_row` (fn and within_budget string). Its assertions stay; it still holds because the record has no routing.
   - Add:
     ```rust
     #[test]
     fn logs_gates_follow_the_record_not_the_mode() {
         crate::mnemo2::test_budget::within_budget_sync("logs_gates_follow_the_record_not_the_mode", move || {
             // build a record with the file's existing record helper (e.g. worker(path, id) as used near 9236), routing None, reroutes empty
             // assert !logs_routing(&r) && !logs_label(&r)
             // r.routing = Some(WorkerRouting{ hint_tier: None, confidence: None, cleared: false, lead_tier: Some("routine".into()), routed_by: "lead".into(), ran_tier: Some("routine".into()), nudged: None }); assert both true
             // r.routing = None; r.reroutes = vec![<a DispatchRoutingRow::UserReroute as in other tests>]; assert logs_label && !logs_routing
         });
     }
     ```
     Import `logs_label` and `logs_routing` from `super::routing`. If `worker(..)` needs a temp dir, create one with `tempfile::tempdir()` inside the closure.

Rules:
- In Off mode, before S4 lands, nothing changes: Off records have `routing: None`.
- In Shadow, Suggest and Auto, a worker without a routing record (legacy, plan-free test dispatch, audit) no longer logs outcome or nudge_ignored rows. Audits never wrote outcome rows anyway, because `outcome_row` returns None for kind "audit".

Traps:
- If an existing test now fails because a plan-free (`dispatch_with_id`/`dispatch_task`) worker in a non-Off mode no longer writes an outcome row, that is the intended narrowing. Change the expectation to "no row", or give the record a `WorkerRouting`. Name every such test in your report.
- Removing `ClaimedNudge.logs` must not leave an unread field.
- Keep `routing_mode()`, which is still used at routing.rs:788.

Done:
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib -- logs_gates_follow_the_record_not_the_mode legacy_unrouted_merge_writes_no_outcome_row off_mode_model_change_logs_the_user_reroute three_failing_tool_calls_nudge_once` passes.
- [ ] `cargo test --workspace --no-fail-fast` is green.
- [ ] Both clippy commands (`cargo clippy --workspace --all-targets`, `cargo clippy -p mnemo-app --features mnemo2 --all-targets`) show 0 warnings.
- [ ] `cargo test --test boundary` passes.
- [ ] `graph_context logs_routing` shows no caller passing a mode.

Don't touch: dispatch_routing.rs, dispatch.rs, team.rs, the dispatch path in routing.rs, the frontend, laya_settings.rs, route_eval.rs, runtime.rs, src/. No `cargo fmt --all`.

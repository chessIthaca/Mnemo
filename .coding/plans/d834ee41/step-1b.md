**S2 — `WorkerRouting.hint_tier` on the wire (serde alias `laya_tier`), and the ledger's "Laya" column becomes "Hint" (plan d834ee41 step 1, part 2 of 5)**

Tool rule: use Mnemo's search / search_read to find code, graph_context and graph_impact before deleting or renaming any symbol (fix every caller in this sub-step), and memory_search for earlier decisions. Fall back to grep only for exact-string checks.

Intent: Rename the persisted routing field to `hint_tier` without breaking old team.json files. Rename the ledger column. Behaviour does not change.

Tools: use Mnemo's tools before Grep, Glob or Bash grep. Use `graph_context` or `graph_impact` on `WorkerRouting` to find every user, `search` (literal) for `laya_tier` strings, and `memory_search` for earlier decisions. Fall back to Grep only for exact-string checks. Line numbers are from the base commit.

Files and edits:
1. src-tauri/src/mnemo2/team/record.rs, `WorkerRouting` (about 152-170):
   ```rust
   /// The tier the routing hint (kNN over past outcomes) voted for, when it voted.
   /// Old team.json files call it `laya_tier`.
   #[serde(default, alias = "laya_tier")]
   pub hint_tier: Option<String>,
   /// The hint's share (0.0-1.0), when it voted.
   pub confidence: Option<f64>,
   /// Whether the hint cleared `knn_min_share`.
   pub cleared: bool,
   ```
   - Keep the field order: hint_tier, confidence, cleared, lead_tier, routed_by, ran_tier, nudged.
   - The `routed_by` doc becomes: "Who selected the running tier: `lead`, `knn`, `lead_override` or `fallback`. Old records may say `laya`."
   - `routed_by` stays a `String`, so "laya" still parses. Serialization writes `hint_tier` (an alias only affects reading).
2. src-tauri/src/mnemo2/team/persistence.rs about line 623: `convert_legacy_optional_tier(&mut routing.laya_tier)` becomes `&mut routing.hint_tier`. Lines 567 and 572 are `DispatchRoutingRow::LeadOverride { laya_tier, .. }`. KEEP them; that row field keeps its wire name.
3. src-tauri/src/mnemo2/ledger.rs, `render_effort` (127-205):
   - Header: `"| Task | Step | Models | Hint | Routed by | Review rounds | Fix rounds | Findings (high) | Audits |\n"`.
   - Rename the local `laya` to `hint` and read `routing.hint_tier`. The format is unchanged: `"{tier} {conf:.2}"` when cleared, `"unsure {conf:.2}"` when there is a share but it did not clear, else "-".
   - Update the doc comment to "what the routing hint said".
   - routed_by renders as-is except "lead_override", which renders as "lead (override)", as today.
   - Tests:
     - Line 587: assert the new header.
     - Rename `effort_table_shows_laya_and_routed_by` to `effort_table_shows_hint_and_routed_by`. Use `hint_tier` in its three literals. Change w2's `routed_by: "laya"` to `"knn"` and expect `"| `w2` | 2 | test/scripted-a | unsure 0.41 | knn | 0 | 0 | 0 (0) | 0 |"`.
     - Rename `old_records_render_dashes_for_laya` to `old_records_render_dashes_for_the_hint`.
4. src-tauri/src/mnemo2/team/routing.rs and team/dispatch.rs: change every `WorkerRouting` field access or literal from `laya_tier` to `hint_tier`. Sites:
   - routing.rs: about 1027, 1228, 1257, 1268 and 1411, including `routing.laya_tier = ...` inside `spawn_pending_classification`.
   - dispatch.rs: about 262, 383, 403, 408 and 424.

   Parameters named `laya_tier` in `dispatch_route_row` and `dispatch_lead_override_row` may be renamed to `hint_tier`. The `DispatchRoutingRow::LeadOverride { laya_tier: ... }` field itself stays.
5. src-tauri/src/mnemo2/team/tests.rs: every `WorkerRouting { laya_tier: .. }` literal and every `routing.laya_tier` access becomes `hint_tier`. The compiler lists them.
   - JSON lookups on worker routing, such as `status["result"][0]["routing"]["laya_tier"]` at about 9406, become `["hint_tier"]`. Search the literal `"laya_tier"` and decide each hit by context.
   - KEEP `laya_tier` inside `DispatchRoutingRow::LeadOverride { .. }` patterns and literals (for example about 9431) and in raw route or override row JSON.
6. src-tauri/src/mnemo2/runtime/tests.rs:
   - Lines about 809 and 812: `block.laya_tier` becomes `block.hint_tier`, and `routing.laya_tier` becomes `routing.hint_tier`.
   - Line 822: `worker["routing"]["laya_tier"]` becomes `worker["routing"]["hint_tier"]`.
   - (The plan gives this file to step 3, but it does not compile without this edit.)

New test, in team/tests.rs:
```rust
#[test]
fn legacy_worker_routing_with_laya_tier_parses() {
    crate::mnemo2::test_budget::within_budget_sync("legacy_worker_routing_with_laya_tier_parses", move || {
        let old = serde_json::json!({"laya_tier":"high","confidence":0.91,"cleared":true,"lead_tier":null,"routed_by":"laya","nudged":null});
        let routing: WorkerRouting = serde_json::from_value(old).expect("old routing block");
        assert_eq!(routing.hint_tier.as_deref(), Some("high"));
        assert_eq!(routing.routed_by, "laya");
        assert_eq!(routing.ran_tier, None);
        let written = serde_json::to_value(&routing).expect("serialize");
        assert_eq!(written["hint_tier"], "high");
        assert!(written.get("laya_tier").is_none());
        let back: WorkerRouting = serde_json::from_value(written).expect("round trip");
        assert_eq!(back, routing);
        let missing: WorkerRouting = serde_json::from_value(serde_json::json!({"confidence":null,"cleared":false,"lead_tier":"routine","routed_by":"lead","nudged":null})).expect("no hint field");
        assert_eq!(missing.hint_tier, None);
    });
}
```
This proves that an old team.json routing block loads, that the new key is written, and that the field may be missing. Copy the exact `within_budget_sync` call shape from the existing test near tests.rs:128.

Rules: nothing changes in behaviour or row content. `DispatchRoutingRow` variants and fields keep their names.

Traps:
- The serde attribute must be `#[serde(default, alias = "laya_tier")]`. `rename` would break reading of new files.
- Do not rename the `LeadOverride.laya_tier` row field: old logs and route_eval.rs (don't touch) depend on it.
- Renamed tests need matching `within_budget` strings.
- The frontend reads `laya_tier` until S5 lands. That window is acceptable; do not edit the frontend here.

Done:
- [ ] `cargo test -p mnemo-app --features mnemo2 --lib -- legacy_worker_routing_with_laya_tier_parses effort_table_shows_hint_and_routed_by old_records_render_dashes_for_the_hint` passes.
- [ ] `cargo test --workspace --no-fail-fast` is green.
- [ ] `cargo clippy --workspace --all-targets` shows 0 warnings (also with `-p mnemo-app --features mnemo2`).
- [ ] `cargo test --test boundary` passes.
- [ ] A search for `\.laya_tier` in src-tauri/src finds only LeadOverride-row code and laya_settings.rs (a local variable that is not touched).

Don't touch: dispatch logic, the logging gates, the frontend, laya_settings.rs, route_eval.rs, runtime.rs, src/ (kernel). No `cargo fmt --all`.

# Review C — src/agent, src/runtime, src/headless and tests/ (plan 518f76dc, step 4)

Scope: every `#[test]` / `#[tokio::test]` in `src/agent/**`, `src/runtime/**`, `src/headless/**` and
`tests/**` — **981 tests in 53 files**, counted from the source. Read at `0249fbb8`; coverage measured
at `0bb3eaaa` by step 1. This step changes no code: it is a review, and the fixes are the steps in
[§5](#5-proposed-fix-steps).

## 1. Coverage of the area

From `coverage-rust.csv` (per-file line/region summaries; test binaries are not measured, so `tests/**`
has no rows of its own).

| Area | Files | Lines | Line % | Regions | Region % |
|---|---|---|---|---|---|
| `src/agent/` | 23 | 19,134 / 20,239 | 94.54% | 27,350 / 28,636 | 95.51% |
| `src/runtime/` | 5 | 8,072 / 8,461 | 95.40% | 12,084 / 12,574 | 96.10% |
| `src/headless/` | 11 | 5,249 / 6,068 | 86.50% | 8,097 / 9,146 | 88.53% |
| **Total** | **39** | **32,455 / 34,768** | **93.35%** | **47,531 / 50,356** | **94.39%** |

Files under 85% line coverage, worst first. The first three are the ones the plan calls out (<60%).

| File | Line % | Region % | Uncovered lines |
|---|---|---|---|
| `src/headless/codegraph_api.rs` | 28.33% | 20.29% | 86 |
| `src/headless/memory_api.rs` | 46.72% | 45.09% | 122 |
| `src/agent/workflow_handle.rs` | 53.85% | 58.70% | 18 |
| `src/headless/stats.rs` | 72.34% | 71.43% | 26 |
| `src/headless/types.rs` | 78.13% | 78.38% | 7 |
| `src/headless/setup.rs` | 84.65% | 86.15% | 312 |
| `src/agent/turn.rs` | 84.80% | 86.17% | 562 |

Uncovered functions that matter (call-site evidence, `git grep` over `src/`, `src-tauri/` and `tests/`):

- **`codegraph_api.rs` (28.33%)** — only `status()` is ever called from a test
  (`tests/integration/headless_kernel.rs:757,861`). `progress()`, `refresh()`, `rebuild()` and `query()`
  have **no call site in any test**; their only production callers are the app's graph/index views
  (Review A's area). Nothing proves the refresh/rebuild status transitions or a query hit/miss at this seam.
- **`memory_api.rs` (46.72%)** — `resolve_link()` and `backlinks()` have **zero call sites anywhere**
  (not in the kernel, not in `src-tauri`, not in a test). `rebuild_search()`/`rebuild_index()` are reached
  only from the app's memory-maintenance IPC. The API's failure paths (store returns `Err` → the debug
  surface must return `Err`, not an empty page) are unproved: no test makes the store fail.
- **`workflow_handle.rs` (53.85%)** — `UnwiredWorkflow` is constructed only as an inert handle by the
  policy tests (`src/agent/policy.rs:306,343,597,615`) and by `factory.rs:1248`; no test calls a method on
  it and asserts the neutral default that free agents run on (`is_complete`, `lifecycle_state`,
  `allowed_tools`, `expects_progress`, `record_review_round`). The 18 uncovered lines are those bodies.
- **`turn.rs` (84.80%, 562 uncovered lines — the largest absolute gap in the workspace)** — the file has
  only 2 direct tests; it is driven end-to-end from `src/agent/tests.rs`. Step 1 captured per-file
  summaries only, so per-line data is not available to reviewers. By inspection, the pre-turn helpers
  `route_turn_start`, `resolve_routed_model`, `budget_gate`, `step_lane_target` and `spawn_drift_check`
  have no direct test — only whole turns reach them, and their deny/fallback branches are the likeliest
  half of the 562 lines. §3 proposes direct tests.
- **`setup.rs` (84.65%, 312 uncovered)** — the largest headless gap: attach/readiness races and MCP-save
  error branches. `headless_setup.rs` covers the happy paths well; the failure paths are not covered.
- `stats.rs` (72.34%) and `types.rs` (78.13%) are small; `types.rs`'s wire shapes are already locked byte
  for byte by `tests/integration/contract_fixtures.rs::event_fixtures_match_serde`, so its low line count
  is mostly `Display`/helper arms.

## 2. Bad tests, ranked by harm

The agent/runtime mock providers (`MockProvider` in `src/agent/tests.rs`, `QueueProvider` and the
`MockProvider` in `src/runtime/agent.rs`) are event scripts; the tests assert the agent's produced events
and the requests it made, not the script's own contents — I found no test that only asserts its own mock's
script. The harm below is real defects in the tests themselves.

1. **`src/runtime/mod.rs::set_running_for_unknown_agent_is_noop`** — *no assertion at all* (criterion:
   cannot fail). Proven in §6: with `set_running` gutted to a no-op the test still passes. Fix: assert the
   unknown id still reports not-running (`!mgr.is_running(...)` / snapshot unchanged) and add a companion
   `set_running_propagates_to_a_known_agent` that fails on the gutted implementation.
2. **`src/runtime/agent.rs::agent_task_processes_prompt`** — fixed `sleep(100ms)` before `Cancel`; asserts
   only `Started` and one `TextDelta`; never asserts that the cancel it performs is honoured (no `Exited`,
   no `Finished`) (criteria: flaky/time-dependent, weak). Fix: wait for the `TextDelta` event with a bounded
   `next_event(deadline)`, then `Cancel` and assert `Exited`; drop the sleep.
3. **`src/agent/context.rs::summarize_with_interrupt_aborts_on_interrupt`**,
   **`summarize_with_interrupt_aborts_on_cancel`**, **`summarize_with_interrupt_buffers_suggestions`** —
   fixed `tokio::time::sleep(50ms)` "to let the stream start" (criterion: flaky/time-dependent). The
   interrupt/suggestion is queued, so the sleep only slows the test and the assertion can race the summary
   finishing. Fix: have the hanging mock signal a `Notify`/oneshot when it is first polled, await that, then
   send the command.
4. **`src/headless/setup.rs::a_reload_and_a_save_are_serialised_so_disk_wins`**,
   **`separately_opened_setups_serialise_and_disk_wins`**, **`an_mcp_save_does_not_stall_other_settings_saves`**
   — sleep-then-assert-`!is_finished()`: under load the save may not have been polled yet, so the test
   passes for the wrong reason and a broken mutex goes unnoticed (criterion: cannot fail in the harmful
   direction). Fix: reuse the existing apply-pause test hook to await "save entered" before asserting the
   reload is still blocked.
5. **`tests/integration/ipc_bridge.rs::full_agent_event_lifecycle_serializes`** — the only assertion is
   `serde_json::to_string` → `from_str::<SerializableAgentEvent>` of the *same type* (a tautology for wire
   drift) plus `sender.is_none()`; every shape is already locked exactly by
   `contract_fixtures.rs::event_fixtures_match_serde` (criterion: cannot fail; duplicate). Proven in §6:
   a renamed wire field leaves this test green while the fixture test fails. Fix: delete; the sender
   extraction is worth one small table test.
6. **`tests/integration/ipc_bridge.rs::usage_serializes`**, **`finished_serializes`**, **`error_serializes`**,
   **`workflow_state_changed_serializes`**, **`tool_result_serializes`** — duplicate the same variants'
   exact fixtures and assert `json.contains("…")` / `get(…)`, which pass for any event carrying that
   substring or number (criteria: duplicate, weak assertion). Fix: delete; the fixture test is the contract.
7. **`src/runtime/channels.rs::serializable_event_roundtrips_json`** and the `*_roundtrips_json` family
   (`vision_describe_roundtrips_json`, `vision_described_roundtrips_json`, `parked_roundtrips_json`,
   `suggestion_injected_roundtrips_json`, `model_changed_roundtrips_json`,
   `compact_started_into_serializable_no_sender_and_roundtrips`) — the round-trip half cannot observe a
   field rename or tag change (criterion: cannot fail); the `contains("\"kind\":…")` half is weak. Keep the
   `into_serializable` projection half (sender extraction, usize→u32), which is real behaviour. Fix: keep
   the projection assertions; replace the round-trip with an exact `to_value` comparison only where the
   fixtures don't already cover it, otherwise delete.
8. **`src/agent/factory.rs::tools_array_stays_within_context_budget`** — 640 lines, 3 assertions, ~400
   lines of dated ceiling history in comments; a failure names one ceiling among twenty (criterion:
   mega-test so broad a failure says little). Fix: split into
   `deferral_saves_11k_chars_on_a_configured_install` and `every_tool_filter_stays_under_its_ceiling`
   (table), move the history to a doc comment on the ceiling table; same guard, readable failure.
9. **`src/agent/tests.rs::external_policy_on_timeout_mapping`** — 265 lines, 25 assertions spanning the
   gate, allow/deny, turn-end row and timeout mapping; one early failure hides the rest (criterion:
   mega-test). Fix: split per hook kind (`external_policy_gate_*`, `external_policy_turn_end_*`,
   `external_policy_timeout_*`), leaving the protected timeout guard intact by name.
10. **`src/agent/reflex.rs::a_broken_log_path_never_panics_nor_fails_the_caller`** — no assertion; no-panic
    is the only check (criterion: no assert). Keep the no-panic contract but assert the failed append
    returns the input unchanged and no row file appears.
11. **`src/agent/failure_triage.rs::log_labels_are_stable`** — pins the label strings as literals; no
    behaviour depends on the exact text except log compatibility (criterion: pins a copy of a data value).
    Fix: assert the consumer round-trip (`from_log_label(label) == kind`) and keep one literal only where a
    stored-log compatibility promise exists.

## 3. Missing behaviour tests

1. `unwired_workflow_reports_the_free_agent_defaults` (`src/agent/workflow_handle.rs`) — prove
   `is_complete() == false`, the neutral lifecycle state, `allowed_tools() == Complete`,
   `expects_progress() == false`, `record_review_round(...) == Ok`; free agents depend on these.
2. `headless_memory_api_resolves_links_and_backlinks` (`src/headless/memory_api.rs`) — write A→B, assert
   `resolve_link` returns B and `backlinks(B)` contains A; today the functions have no test anywhere.
3. `headless_memory_api_surfaces_a_store_error` — a store that returns `Err` must make the debug surface
   return `Err`, not an empty page.
4. `headless_codegraph_api_refresh_and_rebuild_move_the_status` (`src/headless/codegraph_api.rs`) —
   `status()` before/after `refresh()` shows indexing and then non-zero files/symbols; `rebuild()`
   re-derives the same counts.
5. `headless_codegraph_api_query_hit_and_miss` — a symbol query returns the indexed node; an unknown query
   returns empty (not an error).
6. `turn_resolve_routed_model_falls_back_to_the_agent_model` (new `#[cfg(test)]` module in
   `src/agent/turn.rs`) — a step lane with no target resolves to the agent model; a lane with a target
   resolves to it.
7. `turn_budget_gate_denies_when_the_wall_clock_budget_is_spent` — a spent budget denies the turn and the
   denial carries the budget/remaining values (the message is what the model sees).
8. `turn_step_lane_target_returns_none_for_a_non_lane_agent` — the `None` arm of `step_lane_target`.

## 4. Protected tests found in the area that look weak

41 tests in this area are named in `.coding/plans/*.md` under `## Regression test` (plus the
`cargo_lock_keeps_*` / `ci_workflow` tests in `tests/integration`, which I keep untouched). The ones that
need strengthening without losing the guard:

- **`src/headless/engine.rs::headless_engine_never_advertises_on_screen_browser_tools`** — `#[cfg(feature =
  "browser")]` (and a Windows-only browser path), so under the default `cargo test -p mnemo --lib` it is
  not compiled at all: the guard silently disappears from most runs. Strengthen by adding a non-gated test
  over the factory's `browser` group definition (`src/agent/factory.rs`) asserting every registered browser
  tool name starts with `offscreen_browser_`; that runs in every build and keeps the browser-gated test as
  the end-to-end check.
- **`src/runtime/agent.rs::next_event_waits_out_a_gap_longer_than_the_old_idle_break`** — a real 800 ms
  `sleep` against a 5 s deadline; under a loaded machine (the shared-build box) this is a wall-clock test
  (criterion: time-dependent). Keep the behaviour (`next_event` must not apply an idle break) but drive it
  with `tokio::time::pause`/`advance` or a `Notify` so the gap is virtual, not wall-clock.
- **`src/agent/tests.rs::deepseek_head_stays_byte_stable_across_plan_progress_bumps`** — a byte pin of the
  stable head; it guards a real cache-prefix contract, but a failure prints a huge diff. Keep the guard and
  move the golden text to a committed fixture file so the failure diff is readable.
- **`src/agent/context.rs::compact_below_high_water_mark_mutates_nothing`** — looks like a pin but is strong:
  proven red in §6 by forcing the high-water gate open. No change.

## 5. Proposed fix steps

Disjoint test-file ownership; no step touches another step's files. Fix steps change tests/helpers only —
a test that exposes a product bug is routed to the lead, not fixed here.

| Step | Files owned | Work | Size | Expected coverage change |
|---|---|---|---|---|
| C1 | `tests/integration/ipc_bridge.rs` | Delete the six duplicate/weak tests (§2.5–2.6); add one `into_serializable` sender-extraction table test | trivial | none (fixtures keep the contract); −6 tests |
| C2 | `src/runtime/agent.rs`, `src/runtime/mod.rs` | Replace the 100 ms sleep with a bounded event wait and assert `Exited`; replace `set_running_for_unknown_agent_is_noop` and add the propagation test | routine | +~10 lines in `src/runtime/` |
| C3 | `src/agent/context.rs`, `src/headless/setup.rs` | Six deterministic waits: Notify/pause hook instead of 50–100 ms sleeps | medium | none; removes 6 sleeps and 6 load-sensitive tests |
| C4 | `src/agent/factory.rs`, `src/agent/tests.rs` | Split the two mega-tests (§2.8–2.9) | medium | none; failure locality |
| C5 | `src/headless/memory_api.rs`, `src/headless/codegraph_api.rs`, `src/agent/workflow_handle.rs` | The six missing behaviour tests of §3.1–3.5 | medium | codegraph_api 28.33% → ~80%; memory_api 46.72% → ~60%; workflow_handle 53.85% → ~95% |
| C6 | `src/runtime/channels.rs` | Drop the round-trip halves, keep the `into_serializable` projections and exact-shape assertions | routine | none; −~40 tautological assertions |
| C7 | `src/agent/turn.rs` (new test module only) | Three direct helper tests (§3.6–3.8) | medium | turn.rs 84.80% → ~86%; area 93.35% → ~94% |

## 6. Proof of strength

Every break below was a one-line product-code change, run with a targeted test, then reverted; no break was
committed and `git status` was clean afterwards. Commands: `cargo test -p mnemo --lib -- <name>` and
`cargo test -p mnemo --test integration -- <name>`.

Strong tests, proven by a deliberate break:

| Test | Deliberate break | Result | After revert |
|---|---|---|---|
| `src/agent/dispatch.rs::file_write_success_clears_the_path_drift_state` | removed the `if result.success` guard from the `file_write`/`file_append` arm | FAILED: `assertion failed: file_edit_redirect(&stats, 1, "a.txt").is_some()` | ok |
| `src/headless/session.rs::plan_tests::malformed_stack_does_not_become_an_empty_plan` | replaced the `stack.json` decode error with `unwrap_or(AgentPlanStack { stack: Vec::new() })` | FAILED | ok |
| `src/agent/prompt.rs::workflow_stable_head_bytes_unchanged` | changed one word in the stable head ("continuations" → "a continuation") | FAILED | ok |
| `src/agent/context.rs::compact_below_high_water_mark_mutates_nothing` (protected) | forced the hysteresis gate open with `keep_high.max(keep) * 0` | FAILED | ok |
| `src/agent/approval.rs::needs_approval_autonomous_never` | made `Autonomous` return `safety == NeedsApproval` | FAILED | ok |

A first attempt at the compaction break (`let effective_high = 0;`) did **not compile** — under
`#![deny(warnings)]` the now-unused `keep`/`keep_high` parameters are a hard error — so the break was
rewritten to keep both inputs used and the compile stayed green. That is itself evidence the crate's
warning policy is enforced.

Tests called "cannot fail", proven by a break they do not notice:

| Test | Deliberate break | Result |
|---|---|---|
| `src/runtime/mod.rs::set_running_for_unknown_agent_is_noop` | `set_running` body replaced with `let _ = (id, running);` (a complete no-op) | **PASSED** — it asserts nothing, so a broken `set_running` is invisible |
| `tests/integration/ipc_bridge.rs::full_agent_event_lifecycle_serializes` | `#[serde(rename = "text_v2")]` on `SerializableAgentEvent::TextDelta::text` | **PASSED** — while `contract_fixtures::event_fixtures_match_serde` FAILED on the same break (`fixture drift for event-text-delta`) |

All six proof tests were re-run together after the reverts: `6 passed; 0 failed` (lib), and the two
integration tests were re-run green after the serde revert. The browser-gated
`headless_engine_never_advertises_on_screen_browser_tools` was **not** used as a break proof: it needs
`--features browser` (chromiumoxide), which this review deliberately did not build; that is why §4 asks for
a non-gated companion test.

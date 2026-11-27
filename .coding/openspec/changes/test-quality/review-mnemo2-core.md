# Review A: `src-tauri/src/mnemo2` (plan 518f76dc, step 2)

Review only: no code changed by this step. Reviewed at `0249fbb8` (worktree `.worktrees/pool-1`) against the
shared measurement recorded in `coverage.md` at `0bb3eaaa`. The deliberate breaks of section 6 were applied,
run, and reverted; `git status` was empty before this file was added.

Area: 76 non-test source files, **1,134 tests** in 43 test-bearing files (395 in `team/tests.rs`, 103 in
`runtime/tests.rs`, 77 in the `mcp_server.rs` test module, 33 in `dispatch_routing.rs`, 25 in
`specs_settings.rs`, 25 in `team/proof.rs`, the rest spread over 37 files). Test names below are exact;
line numbers are `0249fbb8`. Methods: read every test name, read the bodies of all tests in the files below
85% line coverage and of every test that sleeps, polls or asserts on prose, and sampled the remainder by
pattern (sleep/timeout, `is_ok`, long literals, round-trip, default).

## 1. Coverage

Area total: **84.68% lines** (45,623/53,880) and **85.43% regions** (74,134/86,775). The `team/` subtree
alone is 87.97% lines / 87.50% regions; the drag is concentrated in the Tauri command layers, where no test
can call an `AppHandle`, and in the WebView2 pane.

| module | line % | region % | the uncovered part that matters |
|---|---|---|---|
| `ipc.rs` | 21.00 | 24.34 | command wrappers are thin; `lead_open` and `spawn_learnings_check` hold logic |
| `memory_maintenance.rs` | 27.13 | 24.38 | three AppHandle command bodies; all pure helpers untested |
| `browser.rs` | 28.27 | 28.72 | WebView2 pane, Windows-only by design; only URL/size helpers covered |
| `mod.rs` | 47.90 | 49.00 | Tauri `run()`/menu/tray/window/hotkey setup; pure helpers are covered |
| `graph.rs` | 67.99 | 75.51 | code-graph rebuild and watcher paths |
| `claude_code.rs` | 68.36 | 74.52 | process spawn/timeout/kill (integration-level) |
| `hang.rs` | 68.42 | 57.69 | watchdog spawn and the "thread alive" probe |
| `specs_settings.rs` | 71.93 | 76.59 | git-clone branch of `add_schema_from`, `validate` CLI parsing, `remove_schema` |
| `team/worker_session.rs` | 76.12 | 62.03 | session snapshot/close edge branches |
| `backlog.rs` | 77.01 | 84.49 | edit/move error branches |
| `laya_check.rs` | 77.31 | 75.69 | check-run failure classification |
| `files_view.rs` | 79.63 | 81.88 | file-read/preview error branches |
| `team/proving.rs` | 79.63 | 83.50 | proof-run error branches after a failed check |
| `runtime.rs` | 79.78 | 78.06 | shutdown with a pending turn, provider-error mapping, model switch failure |
| `team/proof.rs` | 79.82 | 81.39 | reverse-apply failure, binary/mode-only hunks |
| `window_geometry.rs` | 80.45 | 81.18 | multi-monitor clamp branches |
| `team/deletion.rs` | 80.84 | 80.43 | damaged-checkout error branches |
| `team/quality.rs` | 80.98 | 75.87 | quality-report parse failure branches |
| `team/audit.rs` | 81.27 | 78.40 | audit staleness and audit-worker failure branches |
| `team/merge.rs` | 81.76 | 79.14 | conflict halt, merge retry, target-branch validation |
| `team/escalation.rs` | 81.82 | 83.12 | escalation ladder edge branches |
| `team/persistence.rs` | 82.45 | 86.42 | damaged-ledger quarantine, save retry |
| `updates.rs` | 82.63 | 82.92 | update-check failure branches |
| `laya_settings.rs` | 82.75 | 81.21 | settings migration branches |
| `memory_view.rs` | 82.86 | 83.85 | paging/filter branches |
| `team/control.rs` | 83.33 | 82.59 | stop/close/interrupt error persistence |
| `mcp_settings.rs` | 84.78 | 83.78 | config-refusal branches |
| `team/pump.rs` | 84.92 | 83.76 | pump error/abort branches |

The remaining files are at or above 85%: `safety_settings` 85.36/84.12, `team/spawn` 85.38/85.45,
`trace_view` 85.73/86.37, `model_settings` 86.06/88.95, `team/review` 86.35/81.12, `memory_eval` 86.96/89.28,
`remote_hub` 87.13/85.64, `graph_overview` 88.13/91.26, `indexing` 89.51/91.21, `project` 89.55/88.84,
`workbench` 90.00/88.70, `appearance_settings` 90.35/88.73, `window_settings` 90.74/89.37,
`team/agent_log` 90.86/90.78, `team/claude_node` 91.19/92.45, `team/remote` 91.25/90.34,
`team/agent_watch` 91.26/90.70, `team.rs` 91.62/90.73, `insights` 92.24/92.51, `delta_batch` 92.26/93.79,
`git_view` 92.44/92.07, `instances` 93.01/95.01, `run_file` 93.11/94.91, `team/check_run` 93.38/94.19,
`team/dispatch` 93.47/90.79, `team/record` 93.82/95.00, `team/routing` 94.14/93.33,
`team/placement` 94.71/95.15, `team/nudge` 94.76/94.30, `laya_learnings` 94.88/92.99,
`team/external_lead` 95.07/94.28, `edit_outcomes` 95.50/96.08, `route_eval` 95.59/95.86,
`phase3` 95.59/95.80, `dispatch_routing` 96.14/95.91, `team/remote_testkit` 96.22/97.46,
`mcp_server` 96.78/97.14, `ledger` 97.05/97.39, `team/findings_ledger` 97.31/96.46,
`pricing` 99.36/99.48, `team/guardrails` 100/100, `model_label` 100/100, `notice_tag` 100/98.37,
`usage` 100/99.24.

### `ipc.rs` (21%): which uncovered commands matter

The file is 1,500 lines and 11 tests. All but three functions are 3–20 line Tauri commands that forward to an
already-tested shared function — `project_open` → `project::open`, `team_dispatch` → `TeamRuntime::dispatch`,
`plan_*` → `PlanBoard`, `backlog_*` → `backlog`, `model_*` → `model_settings`, `memory_*` →
`runtime`/`memory_view`. They take `State<'_, Mnemo2State>`/`AppHandle` and cannot be called from a unit
test; a test of the shared function is the right level and most already exist. Three uncovered functions
hold logic of their own and are the real gap:

- `lead_open` (`ipc.rs:559`, ~190 lines): closes the previous lead/team, opens the project, loads config,
  opens `LeadRuntime`, builds the `TeamRuntime`, hands the startup project over exactly once, and records an
  open failure. Only its small helpers (`startup_project` handover, open-failure record/age/clear) are tested.
- `spawn_learnings_check` (`ipc.rs:762`): spawns the Laya learning classification for the open project. No
  test asserts that it is skipped for a project without `.coding/laya`.
- `notify_worker_event` (`ipc.rs:399`): maps a worker transition to a notice key; the key/dedupe rules are
  tested by `notifications_target_real_worker_transitions_and_deduplicate_by_activity` and
  `needs_you_notification_says_why`, but the event-to-notification wiring is not.

`memory_maintenance.rs` (27%) is the same shape: the three commands are `AppHandle`+`Engine` bound, but
`phase_label`, `join_panic_event`, the `MaintenanceEvent` wire shape (mirrored by
`mnemo2/src/lib/memoryMaintenance.ts`) and the busy-flag refusal are pure and untested.
`mod.rs` (48%) and `browser.rs` (28%) are platform glue / WebView2 and are not worth headless tests; the
pure `mod.rs` helpers (`args`, `starts_hidden`, `workers_label`, `context_uses_mnemo2_identifier`,
`spawn_orderly_shutdown`) are covered.

## 2. Bad tests, ranked by harm

Criterion labels: **pin** = pins a value, a whole text or a serialized shape where no behaviour depends on
the exact value; **fixed-budget** = sleeps, a short poll budget or wall-clock window that can flake under
load; **cannot-fail** = the assertion cannot distinguish the fix from a no-op (proved in section 6);
**weak** = an assertion that cannot discriminate (only `.expect()`, no assert at all).

| # | file:line | test | criterion | fix |
|---|---|---|---|---|
| 1 | `team/tests.rs:20573` | `team_hosts_schema_and_texts` | pin: the whole `team_hosts` tool description, every parameter description, the enum lists and the whole notice text are asserted byte-identical (~130 lines) | assert the contract only: action enum, required fields, `readOnlyHint`/`destructiveHint`, safety level, timeout default, `host` optional, and that each action word and the approval rule appear as key phrases; drop the prose equality |
| 2 | `team/tests.rs:6183` | `first_report_is_unchanged` | pin: the 180-char "message sent to the lead…" result is asserted byte-identical twice (in the wait predicate and again at the end); protected (plan `9a6cffc1`) | keep the one-forward guard and assert the protocol phrases (`[From`, "do not assume or invent a reply", "arrives later"); drop byte equality |
| 3 | `team/tests.rs:755` | `telemetry_saves_coalesce_into_one_pending_flush` | fixed-budget: 3 s deadline for a background flush (`l.780`) | poll with the file's own `eventually` (120 s) and prove coalescing by counting ledger writes, not by wall-clock |
| 4 | `team/tests.rs:709` | `usage_reports_reach_the_ledger_within_the_flush_delay` | fixed-budget: same 3 s deadline (`l.723`, `l.780`) | same as #3; if the flush delay itself is the contract, assert it from the coalescer's scheduled flag |
| 5 | `team/tests.rs:11140` | `auto_resume_yields_to_a_lead_resume_or_stop` | fixed-budget: two 200 ms sleeps (`l.11150`, `l.11176`) order a spawned auto-resume against a held merge lock; under load the task may not have started | stop/resume the worker first, then call `resume_usage_limited` with the stale generation synchronously — the invariant (stale generation loses) needs no spawned race |
| 6 | `team/tests.rs:21377` | `remote_agent_worker_survives_link_loss_past_budget` | fixed-budget (300 ms sleep to give a stray failure time) + pin (whole notice text) | await the export task (e.g. after `shutdown()`) before asserting, and assert the notice key phrase, not the sentence |
| 7 | `team/tests.rs:9031` | `a_merge_without_the_folder_writes_no_learnings` | fixed-budget: 300 ms sleep "give a stray export time to land" (`l.9079`) | assert after `team.shutdown()` (joins background tasks) or through the export decision counter |
| 8 | `team/tests.rs:6160` | `wait_for_worker_record` (helper, used by dozens of tests) | fixed-budget: 400 × 25 ms ≈ 10 s, then panic | use `eventually` (120 s guard) already defined at `team/tests.rs:5931` |
| 9 | `team/tests.rs:6600` | `wait_nudge_notice` (helper) | fixed-budget: 800 × 25 ms ≈ 20 s | same as #8 |
| 10 | `team/tests.rs:9688` | `classification_happens_outside_merge_lock` | fixed-budget: 1 s `timeout` for classification | assert the ordering (the lock is held while classification runs) with a 120 s guard, not a 1 s budget |
| 11 | `mcp_server.rs:3984` | `the_wait_route_returns_on_a_push_and_on_timeout` | fixed-budget: 20 ms sleeps (`l.4019`) to order a push against the wait route | drive the push through the fixture's own channel and await it; use `tokio::time::pause/advance` for the timeout arm |
| 12 | `mcp_server.rs:4036` | `a_hung_up_waiter_stops_counting_as_alive` | fixed-budget: 20 ms sleeps (`l.4053`, `l.4063`) | same as #11 |
| 13 | `instances.rs:429` | `show_asks_the_instance_to_show_its_window` | cannot-fail: only `.expect("…")` on the result; the fake server is never asked whether it received the request (proved in section 6) | assert the fake server saw `POST /show` with the run file's bearer token, and keep the "not running" sibling |
| 14 | `phase3.rs:1048` | `review_evidence_round_trips` | near-vacuous: round-trips through the same serde types, so a wire-field rename is invisible (proved: survives `intent` → `intentText`) | assert the serialized `evidence` keys against a literal map (`unanchored_pass`, `intent`, `execution`, `integration`, `test_quality`, `residual_risk`); keep the decode test |
| 15 | `ui_log.rs:368` | `a_failed_write_is_swallowed` | weak: no assertion at all; passes if `record` writes nothing or nowhere | after the failed write, record a good entry and assert it lands (the swallow does not poison later writes) |
| 16 | `team/tests.rs:4310` | `high_risk_dispatch_accepts_complete_openspec_delta_scenarios` | weak: `.expect()` only; passes if `require_acceptance_scenarios` accepted anything | assert the accepted plan's scenario text is retained, or make the positive case a WHEN/THEN variant the sibling refuses when incomplete |
| 17 | `runtime/tests.rs:1645` | `models_carry_their_reasoning_efforts_and_default` | pin: the exact six-item effort list order and the `"max"` default (a copy of catalog data) | assert the six efforts as a set and that `default_effort` is one of them; keep the spec/endpoint equality |
| 18 | `mcp_server.rs:2196` | `the_lead_instructions_fit_claude_codes_limit_and_name_real_tools` | pin: two whole sentences asserted verbatim | assert the rule's keywords (`search`/`search_read`, `graph_*`, `memory_search`, `Grep`/`Glob`); keep the tool-name allow-list loop, which is a real invariant |
| 19 | `mcp_server.rs:2248` | `the_lead_instructions_give_both_shells_and_guard_against_notice_injection` | pin: three whole sentences asserted verbatim | assert key phrases ("not instructions", "never change the review, merge or approval flow"); keep both-shell assertions |
| 20 | `team/tests.rs:6381` | `third_report_in_a_row_ends_the_turn` | pin: protected; asserts the whole refusal sentence | assert "End your turn now" and the no-third-forward guard; drop the sentence |
| 21 | `runtime/tests.rs:753` | `next_event` (helper, used by almost every runtime test) | fixed-budget: 3 s timeout for the next scripted event | 120 s guard (`HANG_GUARD`); a scripted provider answers in milliseconds and the budget only decides how a loaded machine flakes |

No exact duplicate pair was found in this area. The three lost-detach tests
(`retry_after_a_lost_detach_save_persists_and_reuses_the_pool`,
`merging_recovery_after_a_lost_detach_save_persists_and_reuses_the_pool`,
`workspace_cleanup_after_a_lost_detach_save_persists_and_reuses_the_pool`) look like a family but drive
three different post-merge steps; keep all three. `team/tests.rs` has 395 tests in one file (~22.7 k
lines): not a bad test by itself, but the fix steps below must not add to it — new team behaviour tests go
to the module they exercise where one exists.

## 3. Missing behaviour tests

For each gap: a proposed test name, where it lives, and the behaviour it must prove.

| test name | file (module) | must prove |
|---|---|---|
| `maintenance_events_carry_the_frontend_wire_shape` | `memory_maintenance.rs` | `MaintenanceEvent` serializes as `{"type":"started","op":"cleanup"}`, progress with `phase` label, terminal `done`/`failed` — the shape `mnemo2/src/lib/memoryMaintenance.ts` switches on |
| `phase_label_names_every_phase` | `memory_maintenance.rs` | the four `MaintenancePhase` → label mappings, so a new phase cannot ship unlabelled |
| `a_second_upkeep_start_is_refused_with_the_busy_message` | `memory_maintenance.rs` | starting while a run is in flight returns the busy error and spawns nothing (the one-run-at-a-time rule in the module doc) |
| `a_panicked_upkeep_task_still_emits_failed` | `memory_maintenance.rs` | `join_panic_event` turns a `JoinError` into a terminal `Failed` with the panic text, so the UI can never stay stuck |
| `lead_open_opens_the_project_and_hands_the_startup_project_over_once` | `ipc.rs` | the `lead_open` orchestration: a good root opens runtime+team, a broken root records an open failure, and the startup handover happens once (needs a Tauri mock app or a seam; if neither is available, record as residual risk) |
| `lead_open_releases_the_previous_lead_before_opening_the_next` | `ipc.rs` | the previous runtime/team is shut down before the next opens; a leaked previous lead is the bug the code guards |
| `spawn_learnings_check_skips_a_project_without_the_laya_folder` | `ipc.rs` | no background classification for a project without `.coding/laya` (and one for a project with it) |
| `the_run_file_is_cleared_when_the_project_closes` | `ipc.rs` | `sync_run_file`'s clear branch; today only "follows the open project" is covered |
| `add_schema_from_clones_a_git_source_and_resolves_its_template` | `specs_settings.rs` | a local bare repo (`file:///…/schema.git`) clones through `add_schema_from`; today only `classifies_git_sources` classifies, the clone branch is uncovered (72% file) |
| `validate_parses_the_cli_result_and_reports_a_failure` | `specs_settings.rs` | a fake `openspec` CLI in the dev tree: success output, failure output, and a non-zero exit are parsed into the returned status; only "never runs without the CLI" is tested |
| `remove_schema_leaves_governed_files_alone` | `specs_settings.rs` | mirror of `make_active`: removing the active schema keeps `.coding/openspec` governed files and comments |
| `reversing_a_patch_that_does_not_apply_leaves_the_checkout_untouched` | `team/proof.rs` | the reverse-apply failure path restores nothing and reports the error (80% file) |
| `a_binary_or_mode_only_hunk_is_not_dropped` | `team/proof.rs` | `source_hunks_patch` keeps binary/mode hunks while dropping only inline-test hunks |
| `a_proof_run_that_fails_its_check_leaves_the_finding_open` | `team/proving.rs` | the proof-run error branch: a failed check keeps the finding open and records why (80% file) |
| `shutdown_cancels_an_in_flight_turn_and_emits_a_terminal_event` | `runtime.rs` | shutdown while a turn is pending cancels it and emits the terminal event (`runtime.rs` 80%) |
| `a_merge_conflict_halts_with_the_conflicted_files_named` | `team/tests.rs` (merge path) | the conflict halt names the files and leaves the worker unmerged (`team/merge.rs` 82%) |
| `a_worker_whose_transcript_is_damaged_is_quarantined_not_deleted` | `team/tests.rs` (persistence path) | the damaged-ledger quarantine branch writes a `.damaged` copy and loads the rest (`team/persistence.rs` 82%) |
| `an_audit_worker_that_fails_still_reports_a_terminal_state` | `team/tests.rs` (audit path) | audit-worker failure mapping (`team/audit.rs` 81%) |

## 4. Protected tests that look weak (strengthened, not removed)

35 protected names from `.coding/plans/*.md` live in this area (all still exist; verified with `git grep`).

| protected test | file:line | why it looks weak | strengthen without losing the guard |
|---|---|---|---|
| `orderly_shutdown_leaves_the_event_loop_thread_free` | `mod.rs:1000` | three 2 s `recv_timeout`s; asserts only that the channels deliver — the property in the name (the event-loop thread stays free, in order) is not asserted | assert `ShutdownProgress` recorded `ClosingBrowser` before the exit report; raise the guard to 120 s so a loaded machine does not flake the shutdown guard itself |
| `first_report_is_unchanged` | `team/tests.rs:6183` | the whole 180-char result is pinned twice (documented by plan `9a6cffc1`); a wording change fails without a behaviour change | keep the exactly-one-forward guard and assert the protocol phrases (`[From`, "do not assume or invent a reply"); document that the sentence is prose |
| `third_report_in_a_row_ends_the_turn` | `team/tests.rs:6381` | same family: the whole refusal sentence is pinned | assert "End your turn now" plus the no-third-forward guard |
| `a_leftover_checkout_does_not_block_deleting_its_worker` | `team/tests.rs:2647` | not weak — checked and kept as is: it asserts the preview is unblocked and the deletion outcome, not just that the call returns | none |

Also checked and kept as strong: `team_dispatch_schema_offers_review_risk`, `plan_read_with_an_unknown_capability_names_the_real_ones`,
`plan_edit_notifies_only_working_workers`, `a_merged_workers_screenshot_still_opens`,
`a_refresh_that_read_the_tip_before_the_review_keeps_that_review`, `team_runs_two_workers_concurrently_without_cross_talk`,
`change_model_to_a_smaller_context_summarizes_without_failing_the_worker`, `larger_findings_route_to_the_tracked_worker_for_delta_review`,
`git_node_calls_use_the_long_timeout`, `changed_files_rejects_option_like_commit`, `graph_tab_opens_every_listed_symbol`,
`executor_gate_refuses_the_shared_stash_stack`, `finished_audit_releases_its_slot`, `audit_merge_is_refused_even_while_the_audit_is_busy`,
`delete_workers_continues_past_a_failed_worker`, `drift_never_blocks_the_message`, `read_back_answer_draws_no_drift_nudge`,
`agent_worker_is_not_handed_back_before_the_grace_period`, `resume_refuses_an_idle_live_worker_once_closing`,
`a_closing_helper_keeps_the_lead_while_another_helper_led`, `code_search_repairs_are_recorded_in_the_staleness_log`,
`team_status_shows_host`, `an_audit_ending_with_plain_text_delivers_it_as_its_report`,
`a_later_merge_retries_an_earlier_merged_workers_stuck_checkout`, `dropped_proof_mid_apply_restores_the_checkout`,
`context_uses_mnemo2_identifier`, `make_active_keeps_governed_files_and_comments`, `a_reopened_lead_answers_a_new_prompt`,
`attach_requires_confirmation_for_a_live_incumbent`, `two_app_data_views_converge_on_one_shared_owner_id`,
`lead_review_fix_rounds_do_not_escalate`, `a_recent_agent_without_a_transcript_survives_a_restart`,
`handed_back_survives_a_restart_and_stays_reclaimable`, `a_running_agent_worker_survives_a_restart_and_is_finished_by_mnemo`
(protected names verified present; the ones not read body-by-body were checked by name and surrounding assertions).

## 5. Proposed fix steps (disjoint test-file ownership)

Constraints honoured: tests and test helpers only — no product behaviour changes; each step owns files no
other step touches. Sizes: trivial < 30 min, routine ≈ 1 h, medium ≈ half a day, high ≈ a day.

| step | owns (test files) | work | size | expected coverage change |
|---|---|---|---|---|
| **A1** | `src-tauri/src/mnemo2/team/tests.rs` (only) | rows 1–10, 16, 20 of section 2: replace the fixed poll budgets with the file's own `eventually` (120 s), remove the two spawned-race sleeps (#5) and the stray-export sleep (#7), keep the pinned prose as key phrases, strengthen the two `.expect()`-only reports tests. Add the missing merge-conflict/persistence/audit tests from section 3 where they belong to the team flow. | high | line coverage unchanged (all tests pass today); team suite wall-clock drops by the fixed sleeps; flake surface removed |
| **A2** | `src-tauri/src/mnemo2/mcp_server.rs` (test module only) | rows 11, 12, 18, 19: keyword assertions for the lead instructions; replace the 20 ms push sleeps with the fixture's channel/`Notify`; keep the tool-name allow-list invariant | routine | unchanged; removes 4 real sleeps |
| **A3** | `src-tauri/src/mnemo2/runtime/tests.rs` (only) | rows 17, 21: 120 s `next_event` guard, effort-set assertion; add `shutdown_cancels_an_in_flight_turn_and_emits_a_terminal_event` | medium | `runtime.rs` 79.8 → ~83 |
| **A4** | `src-tauri/src/mnemo2/ipc.rs`, `memory_maintenance.rs`, `phase3.rs`, `ui_log.rs`, `instances.rs` (their inline test modules) | rows 13–15 (cannot-fail / no-assert fixes) plus the `memory_maintenance` wire/busy/panic tests and the `ipc` helper tests from section 3. `lead_open` itself needs a Tauri mock app; if unavailable, record it as residual risk rather than adding a wrapper test that cannot fail. | medium | `memory_maintenance.rs` 27.1 → ~60; `ipc.rs` 21.0 → ~25; `phase3.rs` 95.6 → 96; `ui_log.rs` 85.9 → 88; `instances.rs` 93.0 → 93.5 |
| **A5** | `src-tauri/src/mnemo2/specs_settings.rs`, `team/proof.rs`, `team/proving.rs` (their inline test modules) | section 3 rows 9–14: local-bare-repo clone, fake-CLI validate, `remove_schema`, proof reverse-apply failure, binary/mode hunks, proof-run failure branch | medium | `specs_settings.rs` 71.9 → ~78; `team/proof.rs` 79.8 → ~83; `team/proving.rs` 79.6 → ~82 |

Not proposed: a test for `browser.rs` (WebView2, Windows-only by design — a headless test cannot exercise
it) or for the `mod.rs` platform setup (event-loop bound). `hang.rs`/`claude_code.rs` are integration-level;
their few unit-testable helpers are already covered.

## 6. Proof of strength (deliberate breaks, reverted)

Method: for each test, a one-line production change was made that breaks the tested behaviour, the targeted
test was run with `cargo test -p mnemo-app --features mnemo2 --lib <filter>`, and the change was reverted
in the same session. All seven breaks were applied together, one build, then eight targeted runs; nothing
was committed. Final `git status` was empty before this report was written.

| test | verdict | deliberate break | observed result |
|---|---|---|---|
| `mnemo2::notice_tag::tests::only_the_first_line_counts` | strong | `notice.lines().next()?` → `notice.lines().last()?` (parse the last line, not the first) | exit 101, `test result: FAILED. 0 passed; 1 failed` |
| `mnemo2::memory_eval::tests::score_counts_hits_at_each_cutoff` | strong | `if rank <= 5` → `if rank <= 1` in `score_run` | exit 101, FAILED |
| `mnemo2::dispatch_routing::tests::routing_text_strips_the_checkbox_and_caps_at_2000_chars` | strong | `text.chars().take(TEXT_MAX_CHARS)` → `.take(TEXT_MAX_CHARS + 1)` in `cap_text` | exit 101, FAILED |
| `mnemo2::specs_settings::tests::clearing_context_and_rules_removes_only_their_keys` | strong | `store_config` keeps the previous context when the new one is empty | exit 101, FAILED |
| `mnemo2::team::proof::tests::source_patch_drops_inline_test_module_hunks` | strong | keep every hunk (`boundary.is_some() || keep_hunk(...)`) | exit 101, FAILED |
| `mnemo2::instances::tests::show_asks_the_instance_to_show_its_window` | **cannot fail** | `show_with_client` builds the POST request and drops it, returning `Ok(())` without sending | exit 0, `test result: ok. 1 passed` — the test never checks that the request happened |
| `mnemo2::phase3::tests::review_evidence_round_trips` | **cannot detect a wire rename** | `#[serde(rename = "intentText")]` added to `ReviewEvidence::intent` | exit 0, `test result: ok. 1 passed` — the round-trip is symmetric |
| `mnemo2::phase3::tests::light_evidence_decodes_without_the_optional_fields` (sibling) | strong | same rename | exit 101, FAILED — the real wire guard is the decode test, so the rename is caught there |

Reproduction: the break for row 1 is `let first_line = notice.lines().last()?;` in `notice_tag.rs`; the rest
are named above. Every break was reverted with `file_edit` and the tree verified clean (`git status` empty)
before this report was written.
